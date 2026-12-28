//! Unit tests ported 1:1 from all 10 `vm/embedded/definition/*_test.go` files plus
//! endianness, key-layout, and round-trip storage tests.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use zenon_common::encoding::hex::{decode_hex, encode_hex};
use zenon_common::math::{I512, U256, U512};
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvError, KvIter, KvRead, KvWrite, MemKv};
use zenon_common::types::{
    Address, Hash, ZenonTokenStandard, ADDRESS_SIZE, HASH_SIZE, PTLC_CONTRACT,
    ZENON_TOKEN_STANDARD_SIZE, ZNN_TOKEN_STANDARD,
};

use crate::abi::{right_pad_bytes, AbiContract, WORD_SIZE};

use super::*;

/// Builds an [`I512`] from any integer literal/primitive (test-only shorthand).
fn bi(v: impl Into<i128>) -> I512 {
    I512::from_i128(v.into())
}

// === CountingDb wrapper (port of per_entity_iteration_test.go) ===

struct CountingDb<'a> {
    inner: &'a dyn KvRead,
    count: Arc<AtomicUsize>,
}

impl<'a> CountingDb<'a> {
    fn new(inner: &'a dyn KvRead) -> Self {
        Self {
            inner,
            count: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

struct CountingIterator<'a> {
    inner: KvIter<'a>,
    count: Arc<AtomicUsize>,
}

impl Iterator for CountingIterator<'_> {
    type Item = Result<(Vec<u8>, Vec<u8>), KvError>;

    fn next(&mut self) -> Option<Self::Item> {
        let item = self.inner.next();
        if item.is_some() {
            self.count.fetch_add(1, Ordering::SeqCst);
        }
        item
    }
}

impl DoubleEndedIterator for CountingIterator<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        let item = self.inner.next_back();
        if item.is_some() {
            self.count.fetch_add(1, Ordering::SeqCst);
        }
        item
    }
}

impl KvRead for CountingDb<'_> {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        self.inner.get(key)
    }

    fn has(&self, key: &[u8]) -> Result<bool, KvError> {
        self.inner.has(key)
    }

    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        Ok(Box::new(CountingIterator {
            inner: self.inner.iter_prefix(prefix)?,
            count: Arc::clone(&self.count),
        }))
    }
}

fn make_address(seed: u8) -> Address {
    let mut b = [0u8; ADDRESS_SIZE];
    b[0] = seed;
    b[19] = 1;
    Address(b)
}

fn make_hash(seed: u8) -> Hash {
    let mut b = [0u8; HASH_SIZE];
    b[0] = seed;
    b[31] = 1;
    Hash::new(&b)
}

fn setup_stakes(db: &mut dyn KvWrite, n_addr: usize, n_stake: usize) -> Vec<Address> {
    let addresses: Vec<Address> = (0..n_addr).map(|i| make_address((i + 1) as u8)).collect();
    for i in 0..n_stake {
        let addr = addresses[i % n_addr];
        let stake = StakeInfo {
            amount: bi(100 + i as i64),
            weighted_amount: bi(200 + i as i64),
            start_time: i as i64,
            revoke_time: 0,
            expiration_time: i as i64 + 1000,
            stake_address: addr,
            id: make_hash(i as u8),
        };
        stake.save(db).unwrap();
    }
    addresses
}

fn setup_liquidity_stakes(db: &mut dyn KvWrite, n_addr: usize, n_stake: usize) -> Vec<Address> {
    let addresses: Vec<Address> = (0..n_addr).map(|i| make_address((i + 1) as u8)).collect();
    for i in 0..n_stake {
        let addr = addresses[i % n_addr];
        let entry = LiquidityStakeEntry {
            amount: bi(100 + i as i64),
            token_standard: ZenonTokenStandard::ZERO,
            weighted_amount: bi(200 + i as i64),
            start_time: i as i64,
            revoke_time: 0,
            expiration_time: i as i64 + 1000,
            stake_address: addr,
            id: make_hash(i as u8),
        };
        entry.save(db).unwrap();
    }
    addresses
}

fn setup_votes(db: &mut dyn KvWrite, id: Hash, n_votes: usize) {
    for i in 0..n_votes {
        let vote = PillarVote {
            id,
            name: GoString::from(format!("{}-pillar", (b'A' + i as u8) as char)),
            vote: VOTE_YES,
        };
        db.put(&vote.key(), &vote.data()).unwrap();
    }
}

// 1. Port of accelerator_prefix_test.go
#[test]
fn test_accelerator_storage_prefix_values() {
    assert_eq!(PROJECT_KEY_PREFIX, 12);
    assert_eq!(PHASE_KEY_PREFIX, 13);
}

// 2. Port of liquidity_alias_test.go
#[test]
fn test_set_token_tuple_aliased_token_standards_rejected() {
    let alias_word = |n: usize| -> Vec<u8> {
        let mut b = vec![0u8; WORD_SIZE];
        b[WORD_SIZE - 8..].copy_from_slice(&(n as u64).to_be_bytes());
        b
    };
    let aliased_set_token_tuple = |n: usize, payload: &str| -> Vec<u8> {
        let padded_len = payload.len().div_ceil(WORD_SIZE) * WORD_SIZE;
        let padded = right_pad_bytes(payload.as_bytes(), padded_len);
        let strings_len = WORD_SIZE + n * WORD_SIZE + WORD_SIZE + padded.len();

        let mut enc = Vec::new();
        enc.extend_from_slice(
            ABI_LIQUIDITY
                .method(SET_TOKEN_TUPLE_METHOD_NAME)
                .unwrap()
                .id(),
        );
        let head = 4 * WORD_SIZE;
        enc.extend_from_slice(&alias_word(head));
        enc.extend_from_slice(&alias_word(head + strings_len));
        enc.extend_from_slice(&alias_word(head + strings_len + WORD_SIZE));
        enc.extend_from_slice(&alias_word(head + strings_len + 2 * WORD_SIZE));
        enc.extend_from_slice(&alias_word(n));
        for _ in 0..n {
            enc.extend_from_slice(&alias_word(n * WORD_SIZE));
        }
        enc.extend_from_slice(&alias_word(payload.len()));
        enc.extend_from_slice(&padded);
        enc.extend_from_slice(&alias_word(0));
        enc.extend_from_slice(&alias_word(0));
        enc.extend_from_slice(&alias_word(0));
        enc
    };

    let payload = "zts1q".repeat(400);
    let err = TokenTuplesParam::unpack(&aliased_set_token_tuple(1000, &payload)).unwrap_err();
    assert!(err.to_string().contains("alias"), "unexpected err: {err}");

    let single = TokenTuplesParam::unpack(&aliased_set_token_tuple(1, &payload)).unwrap();
    assert_eq!(single.token_standards, vec![GoString::from(payload)]);

    let canonical = TokenTuplesParam {
        token_standards: vec![GoString::from("zts1a"), GoString::from("zts1b")],
        znn_percentages: vec![5000, 5000],
        qsr_percentages: vec![5000, 5000],
        min_amounts: vec![bi(1), bi(2)],
    };
    let encoded = canonical.pack().unwrap();
    let decoded = TokenTuplesParam::unpack(&encoded).unwrap();
    assert_eq!(decoded, canonical);
}

// 3. Port of per_entity_iteration_test.go
#[test]
fn test_per_entity_sub_range_iteration() {
    // Stake sub-range
    let mut mem = MemKv::new();
    let addresses = setup_stakes(&mut mem, 5, 20);
    let wrapped = CountingDb::new(&mem);
    let (list, total, weighted) = get_stake_list_by_address(&wrapped, addresses[0]).unwrap();
    assert_eq!(list.len(), 4);
    assert_eq!(wrapped.count(), 4);
    let expected_total: i64 = (0..20).filter(|i| i % 5 == 0).map(|i| 100 + i).sum();
    let expected_weighted: i64 = (0..20).filter(|i| i % 5 == 0).map(|i| 200 + i).sum();
    assert_eq!(total, bi(expected_total));
    assert_eq!(weighted, bi(expected_weighted));

    // Empty entity visits 0 rows
    let empty_wrap = CountingDb::new(&mem);
    let (list, total, weighted) =
        get_stake_list_by_address(&empty_wrap, make_address(200)).unwrap();
    assert!(list.is_empty());
    assert_eq!(total, I512::ZERO);
    assert_eq!(weighted, I512::ZERO);
    assert_eq!(empty_wrap.count(), 0);

    // Revoked skipped
    let mut mem2 = MemKv::new();
    let addr = make_address(1);
    let active = StakeInfo {
        amount: bi(100),
        weighted_amount: bi(200),
        start_time: 1,
        revoke_time: 0,
        expiration_time: 1001,
        stake_address: addr,
        id: make_hash(1),
    };
    active.save(&mut mem2).unwrap();
    let revoked = StakeInfo {
        amount: bi(300),
        weighted_amount: bi(400),
        start_time: 2,
        revoke_time: 500,
        expiration_time: 1002,
        stake_address: addr,
        id: make_hash(2),
    };
    revoked.save(&mut mem2).unwrap();
    let wrapped2 = CountingDb::new(&mem2);
    let (list, _, _) = get_stake_list_by_address(&wrapped2, addr).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, active.id);
    assert_eq!(wrapped2.count(), 2);

    // Shared prefix isolation (stake)
    let mut mem3 = MemKv::new();
    let mut shared = [0u8; 20];
    shared[0] = 0x42;
    shared[19] = 1;
    let a1 = Address(shared);
    shared[19] = 2;
    let a2 = Address(shared);
    for (i, a) in [a1, a2].iter().enumerate() {
        StakeInfo {
            amount: bi(100 + i as i64),
            weighted_amount: bi(200 + i as i64),
            start_time: i as i64,
            revoke_time: 0,
            expiration_time: 1000 + i as i64,
            stake_address: *a,
            id: make_hash((i + 1) as u8),
        }
        .save(&mut mem3)
        .unwrap();
    }
    let w3 = CountingDb::new(&mem3);
    let (list, _, _) = get_stake_list_by_address(&w3, a1).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].stake_address, a1);
    assert_eq!(w3.count(), 1);

    // Liquidity stake sub-range
    let mut mem4 = MemKv::new();
    let addrs4 = setup_liquidity_stakes(&mut mem4, 5, 20);
    let w4 = CountingDb::new(&mem4);
    let (list, total, weighted) = get_liquidity_stake_list_by_address(&w4, addrs4[1]).unwrap();
    assert_eq!(list.len(), 4);
    assert_eq!(w4.count(), 4);
    let exp_t: i64 = (0..20).filter(|i| i % 5 == 1).map(|i| 100 + i).sum();
    let exp_w: i64 = (0..20).filter(|i| i % 5 == 1).map(|i| 200 + i).sum();
    assert_eq!(total, bi(exp_t));
    assert_eq!(weighted, bi(exp_w));

    // Shared prefix isolation (liquidity)
    let mut mem5 = MemKv::new();
    let mut s19 = [0x42u8; 20];
    s19[19] = 1;
    let la1 = Address(s19);
    s19[19] = 2;
    let la2 = Address(s19);
    for (i, a) in [la1, la2].iter().enumerate() {
        LiquidityStakeEntry {
            amount: bi(100 + i as i64),
            token_standard: ZenonTokenStandard::ZERO,
            weighted_amount: bi(200 + i as i64),
            start_time: i as i64,
            revoke_time: 0,
            expiration_time: 1000 + i as i64,
            stake_address: *a,
            id: make_hash((i + 1) as u8),
        }
        .save(&mut mem5)
        .unwrap();
    }
    let w5 = CountingDb::new(&mem5);
    let (list, _, _) = get_liquidity_stake_list_by_address(&w5, la1).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].stake_address, la1);
    assert_eq!(w5.count(), 1);

    // Pillar votes sub-range + shared 31-byte prefix isolation
    let mut mem6 = MemKv::new();
    let mut h_shared = [0x42u8; 32];
    h_shared[31] = 1;
    let id1 = Hash(h_shared);
    h_shared[31] = 2;
    let id2 = Hash(h_shared);
    setup_votes(&mut mem6, id1, 2);
    setup_votes(&mut mem6, id2, 5);
    let w6 = CountingDb::new(&mem6);
    let votes = get_all_pillar_votes(&w6, id1).unwrap();
    assert_eq!(votes.len(), 2);
    assert_eq!(w6.count(), 2);
    assert!(votes.iter().all(|v| v.id == id1));

    let empty_id = make_hash(99);
    let w6_empty = CountingDb::new(&mem6);
    assert!(get_all_pillar_votes(&w6_empty, empty_id)
        .unwrap()
        .is_empty());
    assert_eq!(w6_empty.count(), 0);
}

// 4. Port of ptlc_message_test.go
#[test]
fn test_ptlc_unlock_message_vectors() {
    let entry =
        Hash::from_hex_panic("1111111111111111111111111111111111111111111111111111111111111111");
    let ramp =
        Hash::from_hex_panic("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f");
    let dest =
        Address::from_bytes(&decode_hex("0022222222222222222222222222222222222222").unwrap())
            .unwrap();
    let other =
        Address::from_bytes(&decode_hex("0033333333333333333333333333333333333333").unwrap())
            .unwrap();

    let cases = [
        (
            "chain-zero",
            0u64,
            POINT_TYPE_ED25519,
            entry,
            dest,
            "ab7d242a75992f3c7333b09bd12ba82934f62a8a403fa261d27210e3d1a9bae8",
        ),
        (
            "chain-one",
            1,
            POINT_TYPE_ED25519,
            entry,
            dest,
            "6600c6012a55fa02a3d788ca557097b6e9b1b27aeb04346423d329d6a70eeba4",
        ),
        (
            "chain-69",
            69,
            POINT_TYPE_ED25519,
            entry,
            dest,
            "b14a5e8b2ac8efb130358e57e162f2bdf48462f3201f2ea1490adb4b6465ac8f",
        ),
        (
            "chain-uint32-boundary",
            4_294_967_296,
            POINT_TYPE_ED25519,
            entry,
            dest,
            "fb0c590acdf3babde0159fdd32456404de6149ee053674e56fec7f4be9a02707",
        ),
        (
            "chain-high-bit",
            9_223_372_036_854_775_808,
            POINT_TYPE_ED25519,
            entry,
            dest,
            "6c1d4ec858127a5f7d0179320367016810ce46b3772fd639422d5ade2de38086",
        ),
        (
            "chain-max-uint64",
            u64::MAX,
            POINT_TYPE_ED25519,
            entry,
            dest,
            "bca38aa2df860696bd0b554e508232c884fbabdda4f2a8aff0504ec4c60ab489",
        ),
        (
            "chain-byte-order",
            0x0102030405060708,
            POINT_TYPE_ED25519,
            entry,
            dest,
            "b9b5bd3774bf5edf9f06b3384c832fbba24152acd0ab147ca5a1d5d4fe27324e",
        ),
        (
            "bip340",
            69,
            POINT_TYPE_BIP340,
            entry,
            dest,
            "2330bc4573c8cc58161b5e2cad6945f0624de179f9321952ae79b6f91208b645",
        ),
        (
            "secp256k1-point",
            69,
            POINT_TYPE_SECP256K1_POINT,
            entry,
            dest,
            "b8fc59364c2f6f7e674eaa3f76d089debebc86ae5b1f3c53b172b1d49c692358",
        ),
        (
            "entry-identifier",
            69,
            POINT_TYPE_ED25519,
            ramp,
            dest,
            "be7031dd38dea0704a1eeacee259a308293e4d6e6ff1db1bbd18f62c24171c08",
        ),
        (
            "destination",
            69,
            POINT_TYPE_ED25519,
            entry,
            other,
            "6b23a7211b969c4de47cc43a16a80d899d35ad39cee2e8545eab30c4fe0a92fb",
        ),
    ];

    for (name, chain, pt, id, d, want) in cases {
        let got = encode_hex(&get_ptlc_unlock_message(chain, pt, id, d));
        assert_eq!(got, want, "vector {name}");
    }
}

// 5. Port of ptlc_reclaim_test.go
#[test]
fn test_ptlc_reclaim_message_vectors_and_storage() {
    let creator =
        Address::from_bytes(&decode_hex("0022222222222222222222222222222222222222").unwrap())
            .unwrap();
    let other_creator =
        Address::from_bytes(&decode_hex("0033333333333333333333333333333333333333").unwrap())
            .unwrap();
    let destination =
        Address::from_bytes(&decode_hex("0044444444444444444444444444444444444444").unwrap())
            .unwrap();
    let token = ZenonTokenStandard([0x55; ZENON_TOKEN_STANDARD_SIZE]);
    let other_token = ZenonTokenStandard([0x66; ZENON_TOKEN_STANDARD_SIZE]);
    let ramp_lock =
        decode_hex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f").unwrap();

    let base_terms = || PtlcInfo {
        id: Hash([0x11; HASH_SIZE]),
        time_locked: creator,
        token_standard: token,
        amount: bi(0x3b9a_ca00u64),
        expiration_time: 1_700_000_000,
        point_type: POINT_TYPE_ED25519,
        point_lock: vec![0x11; 32],
        destination,
    };

    type EditFn = Box<dyn Fn(&mut PtlcInfo)>;
    let cases: Vec<(&str, u64, u8, EditFn, &str)> = vec![
        (
            "base",
            69,
            POINT_TYPE_ED25519,
            Box::new(|_| {}),
            "b6fd4d7c9f732211766f9e04cbcfc7ed0d57771cddf601645b71ed11fa7e692b",
        ),
        (
            "chain-zero",
            0,
            POINT_TYPE_ED25519,
            Box::new(|_| {}),
            "056ef85081335a8a1507920693dbd6266adbe9ba354114a80326fb70501f5dd7",
        ),
        (
            "chain-max-uint64",
            u64::MAX,
            POINT_TYPE_ED25519,
            Box::new(|_| {}),
            "b4fa3ba079ea07710c03e82ce84521ddeb1f01d05fc5228bbfbe3ed4f99617bd",
        ),
        (
            "chain-byte-order",
            0x0102030405060708,
            POINT_TYPE_ED25519,
            Box::new(|_| {}),
            "3f7b83457ddfabfb9ea4ddad347e18c7d91b8ffbd29c5d96ee8e0f9a7d979fd6",
        ),
        (
            "bip340-reclaim",
            69,
            POINT_TYPE_BIP340,
            Box::new(|_| {}),
            "1cf43f99a8331e729eb7c76ed5370ca466ecb593635ce75e8d491cda7475cadf",
        ),
        (
            "creator",
            69,
            POINT_TYPE_ED25519,
            Box::new(move |e| e.time_locked = other_creator),
            "70e4b33c933980d87ad8c6551f6c4033062bdb62817f3241b27e11db31b8da56",
        ),
        (
            "open-destination",
            69,
            POINT_TYPE_ED25519,
            Box::new(|e| e.destination = Address::ZERO),
            "09f9fe595a23a31c62a140993bcce9990f06578e1d7b996792520f5798f2b96b",
        ),
        (
            "token",
            69,
            POINT_TYPE_ED25519,
            Box::new(move |e| e.token_standard = other_token),
            "78187a3e26b9373bb2bf72f4c22a5e2f26653d058983c767536d19326615b070",
        ),
        (
            "amount-one",
            69,
            POINT_TYPE_ED25519,
            Box::new(|e| e.amount = bi(1)),
            "b51053faab6fac9c5fea266d01c9dfc497ce14dbe5230632c672ca496a3c2698",
        ),
        (
            "amount-max",
            69,
            POINT_TYPE_ED25519,
            Box::new(|e| e.amount = I512::from_uint(U256::MAX.widen::<8>())),
            "a05d1cda114918a1ffdce6f4e8294ab2156c1a16deebaae7e001548abf12f596",
        ),
        (
            "expiration-byte-order",
            69,
            POINT_TYPE_ED25519,
            Box::new(|e| e.expiration_time = 0x0102030405060708),
            "ef413d368802d2c5c130cfa81214934e612a197558d0a036ffd2838f68e1ded2",
        ),
        (
            "secp256k1-point",
            69,
            POINT_TYPE_ED25519,
            Box::new(|e| {
                e.point_type = POINT_TYPE_SECP256K1_POINT;
                let mut pl = vec![0x02];
                pl.extend_from_slice(&[0x11; 32]);
                e.point_lock = pl;
            }),
            "e9f7486805038bdff0696b86b4a169399f2353fe09ed9c4c0262ab8b4a650ac5",
        ),
        (
            "point-lock",
            69,
            POINT_TYPE_ED25519,
            Box::new(move |e| e.point_lock = ramp_lock.clone()),
            "6ba40a6c48d53de71ae09c2b32638ec174c0d629c5f1c17eaa29e9b5eb0e84c7",
        ),
    ];

    for (name, chain, rt, edit, want) in cases {
        let mut entry = base_terms();
        edit(&mut entry);
        let msg = get_ptlc_reclaim_message(chain, rt, &entry);
        assert_eq!(encode_hex(&msg), want, "reclaim vector {name}");
        entry.id = Hash::new(b"another entry with the same terms");
        assert_eq!(get_ptlc_reclaim_message(chain, rt, &entry), msg);
        assert_ne!(
            msg,
            get_ptlc_unlock_message(chain, rt, entry.id, entry.time_locked)
        );
        assert_ne!(
            msg,
            get_ptlc_unlock_message(chain, entry.point_type, entry.id, entry.destination)
        );
    }

    // Backwards-compatible ABI check + reclaim lock storage
    const JSON_PTLC_BEFORE: &str = r#"[
        {"type":"function","name":"Create","inputs":[{"name":"expirationTime","type":"int64"},{"name":"pointType","type":"uint8"},{"name":"pointLock","type":"bytes"},{"name":"destination","type":"address"}]},
        {"type":"function","name":"Reclaim","inputs":[{"name":"id","type":"hash"}]},
        {"type":"function","name":"Unlock","inputs":[{"name":"id","type":"hash"},{"name":"signature","type":"bytes"}]},
        {"type":"function","name":"ProxyUnlock","inputs":[{"name":"id","type":"hash"},{"name":"destination","type":"address"},{"name":"signature","type":"bytes"}]},
        {"type":"variable","name":"ptlcInfo","inputs":[{"name":"timeLocked","type":"address"},{"name":"tokenStandard","type":"tokenStandard"},{"name":"amount","type":"uint256"},{"name":"expirationTime","type":"int64"},{"name":"pointType","type":"uint8"},{"name":"pointLock","type":"bytes"},{"name":"destination","type":"address"}]}
    ]"#;
    let before = AbiContract::from_json(JSON_PTLC_BEFORE).unwrap();
    for name in [
        CREATE_PTLC_METHOD_NAME,
        RECLAIM_PTLC_METHOD_NAME,
        UNLOCK_PTLC_METHOD_NAME,
        PROXY_UNLOCK_PTLC_METHOD_NAME,
    ] {
        assert_eq!(
            before.method(name).unwrap().id(),
            ABI_PTLC.method(name).unwrap().id()
        );
    }

    // New reclaim-lock method selectors must not collide with any pre-existing PTLC method.
    for name in [
        CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME,
        RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME,
    ] {
        let new_method = ABI_PTLC.method(name).unwrap();
        for (old_name, old_method) in &before.methods {
            assert_ne!(
                old_method.id(),
                new_method.id(),
                "{name} selector collides with {old_name}"
            );
        }
    }

    // Stored PtlcInfo encoding must remain byte-identical to the pre-reclaim-lock ABI and decode
    // identically through ABI_PTLC.
    let enc_info = PtlcInfo {
        id: Hash::new(b"encoding"),
        time_locked: PTLC_CONTRACT,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: bi(123_456_789u64),
        expiration_time: 1_000_000_300,
        point_type: POINT_TYPE_ED25519,
        point_lock: vec![7; 32],
        destination: PTLC_CONTRACT,
    };
    let old_data = before
        .pack_variable(
            VARIABLE_NAME_PTLC_INFO,
            &[
                enc_info.time_locked.into(),
                enc_info.token_standard.into(),
                crate::abi::AbiValue::from(&enc_info.amount),
                enc_info.expiration_time.into(),
                enc_info.point_type.into(),
                crate::abi::AbiValue::Bytes(enc_info.point_lock.clone()),
                enc_info.destination.into(),
            ],
        )
        .unwrap();
    let mut enc_store = MemKv::new();
    enc_info.save(&mut enc_store).unwrap();
    let new_data = enc_store
        .get(&get_ptlc_info_key(enc_info.id))
        .unwrap()
        .unwrap();
    assert_eq!(new_data, old_data, "stored PtlcInfo encoding changed");

    let mut old_store = MemKv::new();
    old_store
        .put(&get_ptlc_info_key(enc_info.id), &old_data)
        .unwrap();
    let decoded = get_ptlc_info(&old_store, enc_info.id).unwrap();
    assert_eq!(decoded.to_string(), enc_info.to_string());

    let mut store = MemKv::new();
    let id = Hash::new(b"reclaim-lock");
    let info = PtlcInfo {
        id,
        time_locked: PTLC_CONTRACT,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: bi(1),
        expiration_time: 1_000_000_300,
        point_type: POINT_TYPE_ED25519,
        point_lock: vec![7; 32],
        destination: Address::ZERO,
    };
    info.save(&mut store).unwrap();
    assert!(get_ptlc_reclaim_lock(&store, id)
        .unwrap_err()
        .is_data_non_existent());

    let lock = PtlcReclaimLock {
        id,
        point_type: POINT_TYPE_BIP340,
        point_lock: vec![9; 32],
    };
    lock.save(&mut store).unwrap();
    assert_eq!(get_ptlc_reclaim_lock(&store, id).unwrap(), lock);
    assert_eq!(get_ptlc_info(&store, id).unwrap(), info);
    lock.delete(&mut store).unwrap();
    assert!(get_ptlc_reclaim_lock(&store, id)
        .unwrap_err()
        .is_data_non_existent());
    assert_eq!(get_ptlc_info(&store, id).unwrap(), info);
    assert_ne!(get_ptlc_reclaim_lock_key(id), get_ptlc_info_key(id));
    assert!(!is_ptlc_info_key(&get_ptlc_reclaim_lock_key(id)));
}

// 6. Port of ptlc_test.go
#[test]
fn test_ptlc_info_key_parsing() {
    let id = Hash::ZERO;
    let valid_key = get_ptlc_info_key(id);
    assert!(unmarshal_ptlc_info_key(&[]).is_err());
    assert!(unmarshal_ptlc_info_key(&valid_key[..valid_key.len() - 1]).is_err());
    let mut long = valid_key.clone();
    long.push(0);
    assert!(unmarshal_ptlc_info_key(&long).is_err());
    let mut wrong_prefix = vec![PTLC_INFO_KEY_PREFIX[0] + 1];
    wrong_prefix.extend_from_slice(id.bytes());
    assert!(unmarshal_ptlc_info_key(&wrong_prefix).is_err());
    assert_eq!(unmarshal_ptlc_info_key(&valid_key).unwrap(), id);
}

// 7. Port of spork_test.go
#[test]
fn test_get_all_sporks_skips_tombstones() {
    let mut context = MemKv::new();
    let real = Spork {
        id: Hash::new(&[1]),
        name: GoString::from("test-spork"),
        description: GoString::new(),
        activated: false,
        enforcement_height: 0,
    };
    context.put(&real.key(), &real.data()).unwrap();

    let tombstone = Spork {
        id: Hash::new(&[2]),
        name: GoString::from("rolled-back-spork"),
        description: GoString::new(),
        activated: false,
        enforcement_height: 0,
    };
    context.put(&tombstone.key(), &tombstone.data()).unwrap();
    context.delete(&tombstone.key()).unwrap();
    assert_eq!(context.get(&tombstone.key()), Ok(None));

    let empty = Spork {
        id: Hash::new(&[3]),
        name: GoString::from("empty-value-spork"),
        description: GoString::new(),
        activated: false,
        enforcement_height: 0,
    };
    context.put(&empty.key(), &[]).unwrap();
    assert_eq!(context.get(&empty.key()), Ok(Some(Vec::new())));

    let sporks = get_all_sporks(&context).unwrap();
    assert_eq!(sporks.len(), 1);
    assert_eq!(sporks[0].id, real.id);
    assert_eq!(sporks[0].name, "test-spork");

    // Community spork height authorization windows
    let params = ProtocolParams::alphanet();
    assert!(!is_community_spork_height_authorized(10_109_239, &params));
    assert!(is_community_spork_height_authorized(10_109_240, &params));
    assert!(is_community_spork_height_authorized(13_243_711, &params));
    assert!(!is_community_spork_height_authorized(13_243_712, &params));
    assert!(!is_community_spork_height_authorized(14_567_886, &params));
    assert!(is_community_spork_height_authorized(14_567_887, &params));
    assert!(is_community_spork_height_authorized(19_791_985, &params));
    assert!(!is_community_spork_height_authorized(19_791_986, &params));
}

// 8. Port of swap_test.go
#[test]
fn test_get_swap_assets_skips_empty_values() {
    let mut context = MemKv::new();
    let real = SwapAssets {
        key_id_hash: Hash::new(&[1]),
        znn: bi(100),
        qsr: bi(200),
    };
    real.save(&mut context).unwrap();
    let empty = Hash::new(&[2]);
    context.put(&get_swap_assets_key(empty), &[]).unwrap();

    let list = get_swap_assets(&context).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].key_id_hash, real.key_id_hash);
}

// 9. Port of tombstone_test.go
#[test]
fn test_tombstones_and_empty_values_skipped_for_sentinels_and_projects() {
    let owner1 = Address([0u8; 20]);
    let mut o2 = [0u8; 20];
    o2[19] = 2;
    let owner2 = Address(o2);
    let mut o3 = [0u8; 20];
    o3[19] = 3;
    let owner3 = Address(o3);

    // Sentinels
    let mut ctx = MemKv::new();
    let real = SentinelInfo {
        owner: owner1,
        registration_timestamp: 0,
        revoke_timestamp: 0,
        znn_amount: bi(100),
        qsr_amount: bi(200),
    };
    ctx.put(&real.key(), &real.data()).unwrap();
    let tomb = SentinelInfo {
        owner: owner2,
        registration_timestamp: 0,
        revoke_timestamp: 0,
        znn_amount: bi(300),
        qsr_amount: bi(400),
    };
    ctx.put(&tomb.key(), &tomb.data()).unwrap();
    ctx.delete(&tomb.key()).unwrap();
    assert_eq!(ctx.get(&tomb.key()), Ok(None));
    ctx.put(&SentinelInfoKey { owner: owner3 }.key(), &[])
        .unwrap();

    let sentinels = get_all_sentinel_info(&ctx).unwrap();
    assert_eq!(sentinels.len(), 1);
    assert_eq!(sentinels[0].owner, owner1);

    let mut count = 0;
    iterate_sentinel_entries(&ctx, |s| {
        count += 1;
        assert_eq!(s.owner, owner1);
        Ok(())
    })
    .unwrap();
    assert_eq!(count, 1);

    // Projects
    let mut pctx = MemKv::new();
    let p_real = Project {
        id: Hash::new(&[1]),
        owner: owner1,
        name: GoString::from("test-project"),
        description: GoString::new(),
        url: GoString::new(),
        znn_funds_needed: bi(1000),
        qsr_funds_needed: bi(2000),
        creation_timestamp: 0,
        last_update_timestamp: 0,
        status: VOTING_STATUS,
        phase_ids: Vec::new(),
    };
    pctx.put(&p_real.key(), &p_real.data()).unwrap();
    let p_tomb = Project {
        id: Hash::new(&[2]),
        owner: owner2,
        name: GoString::from("rolled-back-project"),
        description: GoString::new(),
        url: GoString::new(),
        znn_funds_needed: bi(3000),
        qsr_funds_needed: bi(4000),
        creation_timestamp: 0,
        last_update_timestamp: 0,
        status: VOTING_STATUS,
        phase_ids: Vec::new(),
    };
    pctx.put(&p_tomb.key(), &p_tomb.data()).unwrap();
    pctx.delete(&p_tomb.key()).unwrap();
    assert_eq!(pctx.get(&p_tomb.key()), Ok(None));
    pctx.put(
        &Project {
            id: Hash::new(&[3]),
            owner: owner3,
            name: GoString::new(),
            description: GoString::new(),
            url: GoString::new(),
            znn_funds_needed: I512::ZERO,
            qsr_funds_needed: I512::ZERO,
            creation_timestamp: 0,
            last_update_timestamp: 0,
            status: 0,
            phase_ids: Vec::new(),
        }
        .key(),
        &[],
    )
    .unwrap();

    let projects = get_project_list(&pctx).unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].id, p_real.id);
    assert_eq!(projects[0].name, "test-project");
}

// 10. Port of vote_breakdown_test.go
#[test]
fn test_vote_breakdown_for_pillars() {
    let mut context = MemKv::new();
    let id = make_hash(20);
    for (name, v) in [
        ("active-yes", VOTE_YES),
        ("active-no", VOTE_NO),
        ("active-abstain", VOTE_ABSTAIN),
        ("revoked-yes", VOTE_YES),
        ("revoked-no", VOTE_NO),
    ] {
        let pv = PillarVote {
            id,
            name: GoString::from(name),
            vote: v,
        };
        context.put(&pv.key(), &pv.data()).unwrap();
    }

    let full = get_vote_breakdown(&context, id).unwrap();
    assert_eq!((full.id, full.total, full.yes, full.no), (id, 5, 2, 2));

    let eligible: HashSet<GoString> = ["active-yes", "active-no", "active-abstain", "never-voted"]
        .into_iter()
        .map(GoString::from)
        .collect();
    let filtered = get_vote_breakdown_for_pillars(&context, id, Some(&eligible)).unwrap();
    assert_eq!(
        (filtered.id, filtered.total, filtered.yes, filtered.no),
        (id, 3, 1, 1)
    );

    let other = make_hash(21);
    let pv = PillarVote {
        id: other,
        name: GoString::from("active-yes"),
        vote: VOTE_NO,
    };
    context.put(&pv.key(), &pv.data()).unwrap();
    let filtered2 = get_vote_breakdown_for_pillars(&context, id, Some(&eligible)).unwrap();
    assert_eq!(filtered2, filtered);

    // Empty / None electorate yields all-zero counts.
    let id22 = make_hash(22);
    setup_votes(&mut context, id22, 3);
    assert_eq!(
        get_vote_breakdown_for_pillars(&context, id22, None).unwrap(),
        VoteBreakdown {
            id: id22,
            total: 0,
            yes: 0,
            no: 0
        }
    );
    assert_eq!(
        get_vote_breakdown_for_pillars(&context, id22, Some(&HashSet::new())).unwrap(),
        VoteBreakdown {
            id: id22,
            total: 0,
            yes: 0,
            no: 0
        }
    );
    let unfiltered = get_vote_breakdown(&context, id22).unwrap();
    assert_eq!((unfiltered.total, unfiltered.yes, unfiltered.no), (3, 3, 0));
}

// 11. Explicit endianness verification (LE RewardDepositHistory & PillarEpochHistory vs BE PillarEpochTerms)
#[test]
fn test_little_endian_vs_big_endian_storage_keys() {
    let epoch: u64 = 0x0102_0304_0506_0708;
    let addr = make_address(7);

    // RewardDepositHistory: [0x84] || addr[20] || le_u64(epoch)
    let rdh_key = get_reward_deposit_history_entry_key(epoch, &addr);
    assert_eq!(rdh_key.len(), 1 + 20 + 8);
    assert_eq!(rdh_key[0], 0x84);
    assert_eq!(&rdh_key[1..21], addr.bytes());
    assert_eq!(
        &rdh_key[21..29],
        &[0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01]
    );

    // PillarEpochHistory: [0x05] || le_u64(epoch) || name
    let peh_key = get_pillar_epoch_history_entry_key(epoch, "alpha");
    assert_eq!(peh_key[0], 0x05);
    assert_eq!(
        &peh_key[1..9],
        &[0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01]
    );
    assert_eq!(&peh_key[9..], b"alpha");

    // PillarEpochTerms: [0x06] || SHA3_256(name) || be_u64(effective_epoch)
    let pet_key = get_pillar_epoch_terms_key("alpha", epoch);
    assert_eq!(pet_key.len(), 1 + 32 + 8);
    assert_eq!(pet_key[0], 0x06);
    assert_eq!(&pet_key[1..33], Hash::new(b"alpha").bytes());
    assert_eq!(
        &pet_key[33..41],
        &[0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]
    );

    // Round-trip through MemKv
    let mut store = MemKv::new();
    let rdh = RewardDepositHistory {
        epoch,
        address: addr,
        znn: bi(12345),
        qsr: bi(67890),
    };
    rdh.save(&mut store).unwrap();
    assert_eq!(
        get_reward_deposit_history(&store, epoch, &addr).unwrap(),
        rdh
    );

    let peh = PillarEpochHistory {
        name: GoString::from("alpha"),
        epoch,
        give_block_reward_percentage: 50,
        give_delegate_reward_percentage: 25,
        produced_block_num: 100,
        expected_block_num: 101,
        weight: bi(999_999),
    };
    peh.save(&mut store).unwrap();
    assert_eq!(
        get_pillar_epoch_history_list(&store, epoch).unwrap(),
        vec![peh]
    );

    let pet1 = PillarEpochTerms {
        name: GoString::from("alpha"),
        effective_epoch: 10,
        give_block_reward_percentage: 40,
        give_delegate_reward_percentage: 30,
    };
    let pet2 = PillarEpochTerms {
        name: GoString::from("alpha"),
        effective_epoch: 300,
        give_block_reward_percentage: 60,
        give_delegate_reward_percentage: 20,
    };
    pet2.save(&mut store).unwrap();
    pet1.save(&mut store).unwrap();
    // Big-endian key ordering returns ascending EffectiveEpoch!
    assert_eq!(
        get_pillar_epoch_terms_list(&store, "alpha").unwrap(),
        vec![pet1, pet2]
    );

    // Bridge wrap request key & newest-first scan order + TokenPair ErrNotFound
    let id_old = make_hash(1);
    let id_new = make_hash(2);
    let wrap_old = WrapTokenRequest {
        network_class: EVM_CLASS,
        chain_id: 1,
        id: id_old,
        to_address: GoString::from("0xabc"),
        token_standard: ZNN_TOKEN_STANDARD,
        token_address: GoString::from("0xdef"),
        amount: bi(1000),
        fee: bi(10),
        signature: GoString::new(),
        creation_momentum_height: 50,
    };
    let wrap_new = WrapTokenRequest {
        id: id_new,
        creation_momentum_height: 100,
        ..wrap_old.clone()
    };
    wrap_old.save(&mut store).unwrap();
    wrap_new.save(&mut store).unwrap();
    let wraps = get_wrap_token_requests(&store).unwrap();
    assert_eq!(wraps.len(), 2);
    assert_eq!(wraps[0].id, id_new);
    assert_eq!(wraps[1].id, id_old);
    assert_eq!(
        get_wrap_token_request_by_id(&store, id_old).unwrap(),
        wrap_old
    );

    let tp_err = get_token_pair_variable(&store, EVM_CLASS, 1, ZNN_TOKEN_STANDARD).unwrap_err();
    assert!(tp_err.is_not_found());
}

// 12. Comprehensive storage roundtrips, bridge scanners, JSON marshal formats, and ProtocolParams defaults
#[test]
fn test_storage_roundtrips_bridge_scanners_and_json_formats() {
    let mut store = MemKv::new();
    let addr = make_address(9);
    let custom_admin = make_address(42);
    let custom_params = ProtocolParams::alphanet()
        .with_initial_bridge_administrator(custom_admin)
        .with_bridge_delays(111, 222, 333)
        .with_dynamic_plasma_defaults(999_000, 111_000, 222_000);

    // Common defaults & roundtrips
    assert_eq!(
        get_reward_deposit(&store, &addr).unwrap(),
        RewardDeposit::new(addr)
    );
    let rd = RewardDeposit {
        address: addr,
        znn: bi(1_000_000_000u64),
        qsr: bi(2_000_000_000u64),
    };
    rd.save(&mut store).unwrap();
    assert_eq!(get_reward_deposit(&store, &addr).unwrap(), rd);
    let rd_json = serde_json::to_string(&rd).unwrap();
    assert!(rd_json.contains("\"znnAmount\":\"1000000000\""));
    assert_eq!(serde_json::from_str::<RewardDeposit>(&rd_json).unwrap(), rd);
    rd.delete(&mut store).unwrap();
    assert_eq!(
        get_reward_deposit(&store, &addr).unwrap(),
        RewardDeposit::new(addr)
    );

    assert_eq!(get_last_update(&store).unwrap().height, 0);
    LastUpdateVariable { height: 777 }.save(&mut store).unwrap();
    assert_eq!(get_last_update(&store).unwrap().height, 777);

    assert_eq!(get_last_epoch_update(&store).unwrap().last_epoch, -1);
    LastEpochUpdate { last_epoch: 12 }.save(&mut store).unwrap();
    assert_eq!(get_last_epoch_update(&store).unwrap().last_epoch, 12);

    assert_eq!(get_qsr_deposit(&store, &addr).unwrap().qsr, I512::ZERO);
    let qd = QsrDeposit {
        address: addr,
        qsr: bi(50_000),
    };
    qd.save(&mut store).unwrap();
    assert_eq!(get_qsr_deposit(&store, &addr).unwrap(), qd);
    qd.delete(&mut store).unwrap();

    let vh = VotableHash {
        id: make_hash(55),
        exists: true,
    };
    vh.save(&mut store).unwrap();
    assert_eq!(get_votable_hash(&store, vh.id).unwrap(), vh);
    vh.delete(&mut store).unwrap();
    assert!(get_votable_hash(&store, vh.id)
        .unwrap_err()
        .is_data_non_existent());

    assert!(get_time_challenge_info_variable(&store, "SetTokenPair")
        .unwrap()
        .is_none());
    let tc = TimeChallengeInfo {
        method_name: GoString::from("SetTokenPair"),
        params_hash: make_hash(77),
        challenge_start_height: 1234,
    };
    tc.save(&mut store).unwrap();
    assert_eq!(
        get_time_challenge_info_variable(&store, "SetTokenPair")
            .unwrap()
            .unwrap(),
        tc
    );
    tc.delete(&mut store).unwrap();

    let sec_custom = get_security_info_variable_with_params(&store, &custom_params).unwrap();
    assert_eq!(sec_custom.administrator_delay, 111);
    assert_eq!(sec_custom.soft_delay, 222);

    // Plasma defaults with_params & FusionInfo/FusedAmount roundtrip
    let pv_custom = get_plasma_variables_with_params(&store, &custom_params).unwrap();
    assert_eq!(pv_custom.max_base_plasma_in_momentum, 999_000);
    pv_custom.save(&mut store).unwrap();
    assert_eq!(get_plasma_variables(&store).unwrap(), pv_custom);

    let fi = FusionInfo {
        owner: addr,
        id: make_hash(31),
        amount: bi(10_000_000_000u64),
        expiration_height: 3600,
        beneficiary: custom_admin,
    };
    fi.save(&mut store).unwrap();
    assert_eq!(get_fusion_info(&store, addr, fi.id).unwrap(), fi);
    let (flist, fsum) = get_fusion_info_list_by_owner(&store, addr).unwrap();
    assert_eq!(flist, vec![fi.clone()]);
    assert_eq!(fsum, fi.amount);

    let fa = FusedAmount {
        beneficiary: custom_admin,
        amount: fi.amount,
    };
    fa.save(&mut store).unwrap();
    assert_eq!(get_fused_amount(&store, custom_admin).unwrap(), fa);

    // Bridge defaults with_params, NetworkInfo, TokenPair, TokenPairParam::hash, Unwrap & Scanners
    let mut bridge_store = MemKv::new();
    let bi_custom = get_bridge_info_variable_with_params(&bridge_store, &custom_params).unwrap();
    assert_eq!(bi_custom.administrator, custom_admin);
    assert_eq!(bi_custom.unhalt_duration_in_momentums, 333);

    let pair = TokenPair {
        token_standard: ZNN_TOKEN_STANDARD,
        token_address: GoString::from("0xAbCdEf"),
        bridgeable: true,
        redeemable: true,
        owned: false,
        min_amount: bi(500),
        fee_percentage: 100,
        redeem_delay: 10,
        metadata: GoString::from("{}"),
    };
    let net = NetworkInfo {
        network_class: EVM_CLASS,
        id: 1,
        name: GoString::from("Ethereum"),
        contract_address: GoString::from("0x1234"),
        metadata: GoString::from("{}"),
        token_pairs: Some(vec![pair.clone()]),
    };
    encode_network_info(&net)
        .unwrap()
        .save(&mut bridge_store)
        .unwrap();
    assert_eq!(
        get_network_info_variable(&bridge_store, EVM_CLASS, 1).unwrap(),
        net
    );
    assert_eq!(
        Listing::networks().collect(&bridge_store).unwrap(),
        vec![net]
    );
    assert_eq!(
        get_token_pair_variable(&bridge_store, EVM_CLASS, 1, ZNN_TOKEN_STANDARD).unwrap(),
        pair
    );

    let tp_upper = TokenPairParam {
        network_class: EVM_CLASS,
        chain_id: 1,
        token_standard: ZNN_TOKEN_STANDARD,
        token_address: GoString::from("0xABCDEF"),
        bridgeable: true,
        redeemable: true,
        owned: false,
        min_amount: bi(500),
        fee_percentage: 100,
        redeem_delay: 10,
        metadata: GoString::from("{}"),
    };
    let tp_lower = TokenPairParam {
        token_address: GoString::from("0xabcdef"),
        ..tp_upper.clone()
    };
    assert_eq!(tp_upper.hash(), tp_lower.hash());

    let unwrap_req = UnwrapTokenRequest {
        registration_momentum_height: 200,
        network_class: EVM_CLASS,
        chain_id: 1,
        transaction_hash: make_hash(88),
        log_index: 3,
        to_address: addr,
        token_address: GoString::from("0xabcdef"),
        token_standard: ZNN_TOKEN_STANDARD,
        amount: bi(42_000),
        signature: GoString::from("sig"),
        redeemed: 0,
        revoked: 0,
    };
    unwrap_req.save(&mut bridge_store).unwrap();
    assert_eq!(
        get_unwrap_token_request_by_tx_hash_and_log(&bridge_store, unwrap_req.transaction_hash, 3)
            .unwrap(),
        unwrap_req
    );
    let mut scanned_unwraps = Vec::new();
    scan_unwrap_token_requests::<DefinitionError, _, _>(
        &bridge_store,
        || Ok(()),
        |k, v| {
            scanned_unwraps.push(parse_unwrap_token_request(k, v)?);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(scanned_unwraps, vec![unwrap_req.clone()]);

    // A wrap key too short to hold an id is not a request; go-zenon-v1's scan walks past it.
    let mut bad_store = MemKv::new();
    bad_store
        .put(&[WRAP_TOKEN_REQUEST_KEY_PREFIX[0], 1, 2], &[1])
        .unwrap();
    scan_wrap_token_requests::<DefinitionError, _, _>(
        &bad_store,
        || Ok(()),
        |key, _| panic!("visited {key:?}"),
    )
    .unwrap();

    // LiquidityInfo defaults with_params + encode/decode + JSON
    let mut liq_store = MemKv::new();
    let li_custom = get_liquidity_info_with_params(&liq_store, &custom_params).unwrap();
    assert_eq!(li_custom.administrator, custom_admin);
    let li = LiquidityInfo {
        administrator: custom_admin,
        is_halted: true,
        znn_reward: bi(10),
        qsr_reward: bi(20),
        token_tuples: vec![TokenTuple {
            token_standard: GoString::from(ZNN_TOKEN_STANDARD.to_string()),
            znn_percentage: 10_000,
            qsr_percentage: 10_000,
            min_amount: bi(100),
        }],
    };
    encode_liquidity_info(&li)
        .unwrap()
        .save(&mut liq_store)
        .unwrap();
    assert_eq!(get_liquidity_info(&liq_store).unwrap(), li);
    let li_json = serde_json::to_string(&li).unwrap();
    assert_eq!(serde_json::from_str::<LiquidityInfo>(&li_json).unwrap(), li);

    // Phase JSON (`projectID` key + string amounts) & PtlcInfo strict amount JSON
    let phase = Phase {
        id: make_hash(1),
        project_id: make_hash(2),
        name: GoString::from("p1"),
        description: GoString::from("desc"),
        url: GoString::from("https://zenon.network"),
        znn_funds_needed: bi(100),
        qsr_funds_needed: bi(200),
        creation_timestamp: 10,
        accepted_timestamp: 20,
        status: PAID_STATUS,
    };
    let phase_json = serde_json::to_string(&phase).unwrap();
    assert!(phase_json.contains("\"projectID\""));
    assert_eq!(serde_json::from_str::<Phase>(&phase_json).unwrap(), phase);

    let bad_ptlc_json = r#"{"id":"0000000000000000000000000000000000000000000000000000000000000000","timeLocked":"z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f","tokenStandard":"zts1znnxxxxxxxxxxxxx9z4ulx","amount":"not-a-number","expirationTime":1,"pointType":0,"pointLock":"AAAA","destination":"z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f"}"#;
    assert!(serde_json::from_str::<PtlcInfo>(bad_ptlc_json).is_err());

    // HTLC storage + Display + JSON
    let mut htlc_store = MemKv::new();
    let htlc = HtlcInfo {
        id: make_hash(61),
        time_locked: addr,
        hash_locked: custom_admin,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: bi(555),
        expiration_time: 9999,
        hash_type: HASH_TYPE_SHA3,
        key_max_size: 32,
        hash_lock: vec![0xaa; 32],
    };
    htlc.save(&mut htlc_store).unwrap();
    assert_eq!(get_htlc_info(&htlc_store, htlc.id).unwrap(), htlc);
    let htlc_json = serde_json::to_string(&htlc).unwrap();
    assert_eq!(serde_json::from_str::<HtlcInfo>(&htlc_json).unwrap(), htlc);
    assert!(htlc.to_string().contains("HashLock:"));
}

// 13. Genesis / JSON-RPC wire key parity and strict serde_helpers validation
#[test]
fn test_genesis_rpc_json_wire_parity_and_serde_helpers() {
    // Real alphanet genesis PillarInfo ("Zeus") from go-zenon-dev/chain/genesis/embedded_genesis_string.go
    let alphanet_pillar_json = r#"{
        "Amount": 1500000000000,
        "BlockProducingAddress": "z1qpecepafw0m6pyxd9lx0vngpqkrsd6f44gjx2v",
        "GiveBlockRewardPercentage": 4,
        "GiveDelegateRewardPercentage": 30,
        "Name": "Zeus",
        "PillarType": 1,
        "RegistrationTime": 1637755200,
        "RevokeTime": 0,
        "RewardWithdrawAddress": "z1qz3n2ezt9uxk2zeus3sy550tyr8la4vhgfq48v",
        "StakeAddress": "z1qz3n2ezt9uxk2zeus3sy550tyr8la4vhgfq48v"
    }"#;
    let zeus: PillarInfo = serde_json::from_str(alphanet_pillar_json).unwrap();
    assert_eq!(zeus.name, "Zeus");
    assert_eq!(zeus.amount, bi(1_500_000_000_000u64));
    assert_eq!(zeus.registration_time, 1_637_755_200);
    assert_eq!(zeus.revoke_time, 0);
    assert_eq!(zeus.give_block_reward_percentage, 4);
    assert_eq!(zeus.give_delegate_reward_percentage, 30);
    assert_eq!(zeus.pillar_type, LEGACY_PILLAR_TYPE);
    assert!(zeus.is_active());

    let zeus_out = serde_json::to_string(&zeus).unwrap();
    for key in [
        "\"Name\":\"Zeus\"",
        "\"BlockProducingAddress\":",
        "\"RewardWithdrawAddress\":",
        "\"StakeAddress\":",
        "\"Amount\":1500000000000",
        "\"RegistrationTime\":1637755200",
        "\"RevokeTime\":0",
        "\"GiveBlockRewardPercentage\":4",
        "\"GiveDelegateRewardPercentage\":30",
        "\"PillarType\":1",
    ] {
        assert!(zeus_out.contains(key), "missing {key} in {zeus_out}");
    }
    assert_eq!(serde_json::from_str::<PillarInfo>(&zeus_out).unwrap(), zeus);

    // DelegationInfo PascalCase JSON (Genesis PillarContractConfig.Delegations)
    let del_json = r#"{"Backer":"z1qz3n2ezt9uxk2zeus3sy550tyr8la4vhgfq48v","Name":"Zeus"}"#;
    let del: DelegationInfo = serde_json::from_str(del_json).unwrap();
    assert_eq!(del.name, "Zeus");
    assert_eq!(serde_json::to_string(&del).unwrap(), del_json);

    // TimeChallengeInfo PascalCase JSON
    let tc = TimeChallengeInfo {
        method_name: GoString::from("SetTokenPair"),
        params_hash: make_hash(7),
        challenge_start_height: 42,
    };
    let tc_json = serde_json::to_string(&tc).unwrap();
    assert!(tc_json.contains("\"MethodName\":\"SetTokenPair\""));
    assert!(tc_json.contains("\"ParamsHash\":"));
    assert!(tc_json.contains("\"ChallengeStartHeight\":42"));
    assert_eq!(
        serde_json::from_str::<TimeChallengeInfo>(&tc_json).unwrap(),
        tc
    );

    // PlasmaVariables PascalCase JSON
    let pv = PlasmaVariables::defaults();
    let pv_json = serde_json::to_string(&pv).unwrap();
    assert!(pv_json.contains("\"MaxBasePlasmaInMomentum\":4200000"));
    assert!(pv_json.contains("\"FusedPlasmaTarget\":1050000"));
    assert!(pv_json.contains("\"PowPlasmaTarget\":1050000"));
    assert!(pv_json.contains("\"MaxPriceChangePercent\":10"));
    assert!(pv_json.contains("\"PriceChangeDenominator\":20"));
    assert_eq!(
        serde_json::from_str::<PlasmaVariables>(&pv_json).unwrap(),
        pv
    );

    // RewardDepositHistory: Epoch (PascalCase) + address/znnAmount/qsrAmount (camelCase)
    let rdh = RewardDepositHistory {
        epoch: 9,
        address: Address::ZERO,
        znn: bi(100),
        qsr: bi(200),
    };
    let rdh_json = serde_json::to_string(&rdh).unwrap();
    assert!(rdh_json.contains("\"Epoch\":9"));
    assert!(rdh_json.contains("\"address\":"));
    assert!(rdh_json.contains("\"znnAmount\":100"));
    assert!(rdh_json.contains("\"qsrAmount\":200"));
    assert_eq!(
        serde_json::from_str::<RewardDepositHistory>(&rdh_json).unwrap(),
        rdh
    );

    // Other untagged Go structs serialize in PascalCase
    assert_eq!(
        serde_json::to_string(&LastUpdateVariable { height: 5 }).unwrap(),
        r#"{"Height":5}"#
    );
    assert_eq!(
        serde_json::to_string(&LastEpochUpdate { last_epoch: -1 }).unwrap(),
        r#"{"LastEpoch":-1}"#
    );
    assert!(serde_json::to_string(&QsrDeposit {
        address: Address::ZERO,
        qsr: bi(7),
    })
    .unwrap()
    .contains("\"Qsr\":7"));
    assert!(serde_json::to_string(&VotableHash {
        id: Hash::ZERO,
        exists: true,
    })
    .unwrap()
    .contains("\"Exists\":true"));
    assert!(serde_json::to_string(&FusedAmount {
        beneficiary: Address::ZERO,
        amount: bi(11),
    })
    .unwrap()
    .contains("\"Beneficiary\":"));
    assert_eq!(
        serde_json::to_string(&ParamRetrieveAssets {
            public_key: GoString::from("pk"),
            signature: GoString::from("sig"),
        })
        .unwrap(),
        r#"{"PublicKey":"pk","Signature":"sig"}"#
    );

    // bigint_number: rejects quoted strings, "+123", underscores, floats; accepts null -> 0 & arbitrary-precision integers
    let huge = I512::from_uint(U512::P256.checked_add(U512::from_u64(99)).unwrap());
    let swap_huge = format!(
        r#"{{"keyIdHash":"0000000000000000000000000000000000000000000000000000000000000000","znn":{huge},"qsr":null}}"#
    );
    let parsed_swap: SwapAssets = serde_json::from_str(&swap_huge).unwrap();
    assert_eq!(parsed_swap.znn, huge);
    assert_eq!(parsed_swap.qsr, I512::ZERO);

    for bad_num in [
        r#""123""#,
        r#""+123""#,
        r#""1_000""#,
        r#""\"123\"""#,
        "1.5",
        "true",
        "[]",
    ] {
        let bad_json = format!(
            r#"{{"keyIdHash":"0000000000000000000000000000000000000000000000000000000000000000","znn":{bad_num},"qsr":0}}"#
        );
        assert!(
            serde_json::from_str::<SwapAssets>(&bad_json).is_err(),
            "bigint_number should reject {bad_num}"
        );
    }

    // bigint_string_strict (PtlcInfo.amount): strict Go SetString(s, 10)
    let make_ptlc = |amount: &str| {
        format!(
            r#"{{"id":"0000000000000000000000000000000000000000000000000000000000000000","timeLocked":"z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f","tokenStandard":"zts1znnxxxxxxxxxxxxx9z4ulx","amount":{amount},"expirationTime":1,"pointType":0,"pointLock":"AQID","destination":"z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f"}}"#
        )
    };
    assert_eq!(
        serde_json::from_str::<PtlcInfo>(&make_ptlc(r#""+42""#))
            .unwrap()
            .amount,
        bi(42)
    );
    assert_eq!(
        serde_json::from_str::<PtlcInfo>(&make_ptlc(r#""-7""#))
            .unwrap()
            .amount,
        bi(-7)
    );
    for bad_amt in [
        r#""1_000""#,
        r#"" 100""#,
        r#""100 ""#,
        r#""""#,
        r#""+""#,
        r#""-""#,
    ] {
        assert!(
            serde_json::from_str::<PtlcInfo>(&make_ptlc(bad_amt)).is_err(),
            "bigint_string_strict should reject {bad_amt}"
        );
    }

    // bigint_string (RewardDeposit): lenient "" / invalid / null -> 0, but >= 2^512 overflow errors
    let make_dep = |znn: &str| {
        format!(
            r#"{{"address":"z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f","znnAmount":{znn},"qsrAmount":"0"}}"#
        )
    };
    for zero_case in [r#""""#, r#""not-a-number""#, "null"] {
        assert_eq!(
            serde_json::from_str::<RewardDeposit>(&make_dep(zero_case))
                .unwrap()
                .znn,
            I512::ZERO
        );
    }
    // 2^512 and -2^512 overflow I512 and MUST error rather than silently clamping to 0.
    let two_pow_512 = "13407807929942597099574024998205846127479365820592393377723561443721764030073546976801874298166903427690031858186486050853753882811946569946433649006084096";
    assert!(
        serde_json::from_str::<RewardDeposit>(&make_dep(&format!("\"{two_pow_512}\""))).is_err()
    );
    assert!(
        serde_json::from_str::<RewardDeposit>(&make_dep(&format!("\"-{two_pow_512}\""))).is_err()
    );

    // bytes_base64: accepts base64 string (including \r\n), null -> [], and JSON byte arrays [1, 2, 3]
    let make_lock = |pl: &str| {
        format!(
            r#"{{"id":"0000000000000000000000000000000000000000000000000000000000000000","pointType":0,"pointLock":{pl}}}"#
        )
    };
    assert_eq!(
        serde_json::from_str::<PtlcReclaimLock>(&make_lock(r#""AQID""#))
            .unwrap()
            .point_lock,
        vec![1, 2, 3]
    );
    assert_eq!(
        serde_json::from_str::<PtlcReclaimLock>(&make_lock(r#""AQ\r\nID""#))
            .unwrap()
            .point_lock,
        vec![1, 2, 3]
    );
    assert_eq!(
        serde_json::from_str::<PtlcReclaimLock>(&make_lock("null"))
            .unwrap()
            .point_lock,
        Vec::<u8>::new()
    );
    assert_eq!(
        serde_json::from_str::<PtlcReclaimLock>(&make_lock("[1, 2, 255]"))
            .unwrap()
            .point_lock,
        vec![1, 2, 255]
    );
    assert!(serde_json::from_str::<PtlcReclaimLock>(&make_lock("[256]")).is_err());
    assert!(serde_json::from_str::<PtlcReclaimLock>(&make_lock("[-1]")).is_err());
    assert!(serde_json::from_str::<PtlcReclaimLock>(&make_lock(r#""!!!""#)).is_err());
}

// 14. C1 non-UTF-8 ABI string preservation across all definition codecs + L4 absent NetworkInfo JSON null
#[test]
fn test_non_utf8_go_string_consensus_parity_and_absent_network_token_pairs_null() {
    let raw_name = GoString(vec![0xff, 0xfe, 0x61]);
    let raw_desc = GoString(vec![0x80, 0xc3, 0x28]);
    let raw_trunc = GoString(vec![0xe0, 0xa0]); // Go emits TWO U+FFFD, not one!

    // Go writes a bad byte as an escape in JSON but as U+FFFD itself elsewhere
    assert_eq!(raw_name.as_bytes(), &[0xff, 0xfe, 0x61]);
    assert_eq!(raw_name.len(), 3);
    assert_eq!(raw_name.to_string_lossy(), "\u{FFFD}\u{FFFD}a");
    assert_eq!(raw_name.to_string(), "\u{FFFD}\u{FFFD}a");
    assert_eq!(
        serde_json::to_string(&raw_name).unwrap(),
        r#""\ufffd\ufffda""#
    );
    assert_eq!(raw_desc.to_string_lossy(), "\u{FFFD}\u{FFFD}(");
    assert_eq!(raw_trunc.to_string_lossy(), "\u{FFFD}\u{FFFD}");
    assert_eq!(
        serde_json::from_str::<GoString>("null").unwrap(),
        GoString::new()
    );

    // Accelerator: CreateProject, AddPhase, stored Project & Phase (zero deal_with_err panics!)
    let param = AcceleratorParam {
        id: make_hash(10),
        name: raw_name.clone(),
        description: raw_desc.clone(),
        url: GoString::from("https://zenon.network/p"),
        znn_funds_needed: bi(100),
        qsr_funds_needed: bi(200),
    };
    let cp_call = param.pack_create_project().unwrap();
    let cp_unpacked = AcceleratorParam::unpack_create_project(&cp_call).unwrap();
    assert_eq!(cp_unpacked.name, raw_name);
    assert_eq!(cp_unpacked.description, raw_desc);
    assert_eq!(cp_unpacked.pack_create_project().unwrap(), cp_call);

    let ap_call = param.pack_phase_method(ADD_PHASE_METHOD_NAME).unwrap();
    let ap_unpacked =
        AcceleratorParam::unpack_phase_method(ADD_PHASE_METHOD_NAME, &ap_call).unwrap();
    assert_eq!(ap_unpacked, param);

    let mut acc_db = MemKv::new();
    let proj = Project {
        id: make_hash(11),
        owner: make_address(1),
        name: raw_name.clone(),
        description: raw_desc.clone(),
        url: GoString::from("https://zenon.network/p"),
        znn_funds_needed: bi(100),
        qsr_funds_needed: bi(200),
        creation_timestamp: 1,
        last_update_timestamp: 2,
        status: VOTING_STATUS,
        phase_ids: vec![make_hash(12)],
    };
    proj.save(&mut acc_db).unwrap();
    assert_eq!(get_project_entry(&acc_db, proj.id).unwrap(), proj);
    assert_eq!(get_project_list(&acc_db).unwrap(), vec![proj.clone()]);

    let ph = Phase {
        id: make_hash(12),
        project_id: proj.id,
        name: raw_name.clone(),
        description: raw_desc.clone(),
        url: GoString::from("https://zenon.network/ph"),
        znn_funds_needed: bi(50),
        qsr_funds_needed: bi(60),
        creation_timestamp: 3,
        accepted_timestamp: 4,
        status: VOTING_STATUS,
    };
    ph.save(&mut acc_db).unwrap();
    assert_eq!(get_phase_entry(&acc_db, ph.id).unwrap(), ph);

    // Common: PillarVote (VoteByName + raw-byte key + fallible parse) & TimeChallengeInfo
    let vote = PillarVote {
        id: proj.id,
        name: raw_name.clone(),
        vote: VOTE_YES,
    };
    let v_call = vote.pack_vote_by_name().unwrap();
    assert_eq!(PillarVote::unpack_vote_by_name(&v_call).unwrap(), vote);
    let mut vote_db = MemKv::new();
    vote.save(&mut vote_db).unwrap();
    assert_eq!(get_pillar_vote(&vote_db, proj.id, &raw_name).unwrap(), vote);
    let tc = TimeChallengeInfo {
        method_name: raw_name.clone(),
        params_hash: make_hash(13),
        challenge_start_height: 99,
    };
    tc.save(&mut vote_db).unwrap();
    assert_eq!(
        get_time_challenge_info_variable(&vote_db, &raw_name)
            .unwrap()
            .unwrap(),
        tc
    );

    // Spork (fallible storage & parse)
    let mut spork_db = MemKv::new();
    let spork = Spork {
        id: make_hash(14),
        name: raw_name.clone(),
        description: raw_desc.clone(),
        activated: true,
        enforcement_height: 500,
    };
    spork.save(&mut spork_db).unwrap();
    assert_eq!(
        get_spork_info_by_id(&spork_db, spork.id).unwrap(),
        Some(spork)
    );

    // Pillars (raw-byte name key + PillarEpochHistory raw-byte LE key roundtrip)
    let mut pillar_db = MemKv::new();
    let pinfo = PillarInfo {
        name: raw_name.clone(),
        block_producing_address: make_address(2),
        reward_withdraw_address: make_address(3),
        stake_address: make_address(4),
        amount: bi(15_000),
        registration_time: 10,
        revoke_time: 0,
        give_block_reward_percentage: 5,
        give_delegate_reward_percentage: 10,
        pillar_type: NORMAL_PILLAR_TYPE,
    };
    pinfo.save(&mut pillar_db).unwrap();
    assert_eq!(get_pillar_info(&pillar_db, &raw_name).unwrap(), pinfo);
    let peh = PillarEpochHistory {
        name: raw_name.clone(),
        epoch: 7,
        give_block_reward_percentage: 5,
        give_delegate_reward_percentage: 10,
        produced_block_num: 1,
        expected_block_num: 2,
        weight: bi(100),
    };
    peh.save(&mut pillar_db).unwrap();
    assert_eq!(
        get_pillar_epoch_history_list(&pillar_db, 7).unwrap(),
        vec![peh]
    );

    // Liquidity (no silent drop of non-UTF-8 TokenTuple!)
    let mut liq_db = MemKv::new();
    let liq = LiquidityInfo {
        administrator: make_address(5),
        is_halted: false,
        znn_reward: bi(1),
        qsr_reward: bi(2),
        token_tuples: vec![TokenTuple {
            token_standard: raw_name.clone(),
            znn_percentage: 5000,
            qsr_percentage: 5000,
            min_amount: bi(10),
        }],
    };
    encode_liquidity_info(&liq)
        .unwrap()
        .save(&mut liq_db)
        .unwrap();
    assert_eq!(get_liquidity_info(&liq_db).unwrap(), liq);

    // Bridge: non-UTF-8 TokenPair is NOT silently dropped, AND L4 absent NetworkInfo serializes `"tokenPairs":null`!
    let mut br_db = MemKv::new();
    let absent = get_network_info_variable(&br_db, EVM_CLASS, 999).unwrap();
    assert_eq!(absent.token_pairs, None);
    assert!(absent.token_pairs_slice().is_empty());
    let absent_json = serde_json::to_string(&absent).unwrap();
    assert!(
        absent_json.contains("\"tokenPairs\":null"),
        "expected null tokenPairs for absent network, got {absent_json}"
    );
    assert!(
        get_token_pair_variable(&br_db, EVM_CLASS, 999, ZNN_TOKEN_STANDARD)
            .unwrap_err()
            .is_not_found()
    );

    // Present network with 0 token pairs serializes `"tokenPairs":[]` (Go make([]TokenPair, 0))
    let empty_net = NetworkInfo {
        network_class: EVM_CLASS,
        id: 2,
        name: raw_name.clone(),
        contract_address: raw_desc.clone(),
        metadata: GoString::from("{}"),
        token_pairs: Some(Vec::new()),
    };
    encode_network_info(&empty_net)
        .unwrap()
        .save(&mut br_db)
        .unwrap();
    let loaded_empty = get_network_info_variable(&br_db, EVM_CLASS, 2).unwrap();
    assert_eq!(loaded_empty, empty_net);
    let empty_json = serde_json::to_string(&loaded_empty).unwrap();
    assert!(
        empty_json.contains("\"tokenPairs\":[]"),
        "expected [] tokenPairs for present empty network, got {empty_json}"
    );

    // Present network with non-UTF-8 TokenPair preserves it without dropping
    let raw_pair = TokenPair {
        token_standard: ZNN_TOKEN_STANDARD,
        token_address: raw_name.clone(),
        bridgeable: true,
        redeemable: true,
        owned: false,
        min_amount: bi(1),
        fee_percentage: 0,
        redeem_delay: 0,
        metadata: raw_desc.clone(),
    };
    let net_with_raw_pair = NetworkInfo {
        network_class: EVM_CLASS,
        id: 3,
        name: raw_name.clone(),
        contract_address: raw_desc.clone(),
        metadata: raw_name.clone(),
        token_pairs: Some(vec![raw_pair.clone()]),
    };
    encode_network_info(&net_with_raw_pair)
        .unwrap()
        .save(&mut br_db)
        .unwrap();
    let loaded_raw = get_network_info_variable(&br_db, EVM_CLASS, 3).unwrap();
    assert_eq!(loaded_raw, net_with_raw_pair);
    assert_eq!(
        get_token_pair_variable(&br_db, EVM_CLASS, 3, ZNN_TOKEN_STANDARD).unwrap(),
        raw_pair
    );
}

// 15. R3: Go `strings.ToLower` 1:1 simple Unicode lowercase parity in `TokenPairParam::hash`
#[test]
fn test_go_strings_to_lower_and_token_pair_param_hash_unicode_parity() {
    use crate::abi::go_strings_to_lower;

    assert_eq!(go_strings_to_lower("0xAbCdEf"), "0xabcdef");
    assert_eq!(go_strings_to_lower("İ"), "i");
    assert_eq!(go_strings_to_lower("ΑΣ"), "ασ");
    assert_eq!(go_strings_to_lower("ΑİΣ"), "αiσ");
    // These have a lower case since Unicode 16; Go 1.26 has the tables of Unicode 15.
    for c in ["\u{a7cb}", "\u{a7cc}", "\u{a7da}", "\u{a7dc}", "\u{10d50}"] {
        assert_eq!(go_strings_to_lower(c), c);
    }

    let make_param = |addr: GoString| TokenPairParam {
        network_class: EVM_CLASS,
        chain_id: 1,
        token_standard: ZNN_TOKEN_STANDARD,
        token_address: addr,
        bridgeable: true,
        redeemable: true,
        owned: false,
        min_amount: bi(500),
        fee_percentage: 100,
        redeem_delay: 10,
        metadata: GoString::from("{}"),
    };

    // Exact SHA3-256 digests computed by real `go-zenon-dev/vm/embedded/definition.TokenPairParam.Hash`
    let i_dot = make_param(GoString::from("0x\u{0130}"));
    let i_ascii = make_param(GoString::from("0xi"));
    assert_eq!(i_dot.hash(), i_ascii.hash());
    assert_eq!(
        encode_hex(&i_dot.hash()),
        "d5bb858c6d5e9cd757b064341abc350b656b956be386d177e14577c49b2454ad"
    );

    let sigma_upper = make_param(GoString::from("0x\u{0391}\u{03A3}"));
    let sigma_lower = make_param(GoString::from("0x\u{03B1}\u{03C3}"));
    assert_eq!(sigma_upper.hash(), sigma_lower.hash());
    assert_eq!(
        encode_hex(&sigma_upper.hash()),
        "2e4d2f47c3a301b9af8d94f27f010dc7817a6565a3d87fc600fdf2b286385503"
    );

    let mut mixed = vec![0xff, 0xfe, b'A'];
    mixed.extend_from_slice("\u{0130}\u{0391}\u{03A3}".as_bytes());
    let mixed_param = make_param(GoString(mixed));
    assert_eq!(
        encode_hex(&mixed_param.hash()),
        "20f074677f991173c7ec799d3152e19cca41d22aff80bf2a685da910d7c37985"
    );
}

// === zenon-testkit shrinking property tests (BUG_CATALOG RS-22 / T8, #165, #261/#262, #269) ===

mod props {
    use zenon_testkit::{check_prop, prop_assert, prop_assert_eq};

    use crate::constants::VmError;

    use super::*;

    fn rand_addr(g: &mut zenon_testkit::Gen<'_>) -> Address {
        Address(g.fixed_bytes::<ADDRESS_SIZE>())
    }

    fn rand_hash(g: &mut zenon_testkit::Gen<'_>) -> Hash {
        Hash::new(&g.fixed_bytes::<HASH_SIZE>())
    }

    /// RS-22 / Trap T8: `RewardDepositHistory` & `PillarEpochHistory` keys carry a
    /// **little-endian** `u64` epoch while `PillarEpochTerms` carries a **big-endian** one; every key
    /// round-trips through its reader and BE terms iterate in ascending numeric epoch order.
    #[test]
    fn prop_le_u64_vs_be_u64_epoch_keys_roundtrip_and_order() {
        check_prop("prop_le_u64_vs_be_u64_epoch_keys", |g| {
            let mut db = MemKv::new();
            let epoch = g.boundary_u64();
            let addr = rand_addr(g);
            let name = g.ascii_string(0..=24);
            let (znn, qsr) = (bi(g.u64()), bi(g.u64()));

            let rdh_key = get_reward_deposit_history_entry_key(epoch, &addr);
            let mut want = vec![REWARD_DEPOSIT_HISTORY_KEY_PREFIX[0]];
            want.extend_from_slice(addr.bytes());
            want.extend_from_slice(&epoch.to_le_bytes());
            prop_assert_eq!(&rdh_key, &want);
            RewardDepositHistory {
                epoch,
                address: addr,
                znn,
                qsr,
            }
            .save(&mut db)
            .map_err(|e| e.to_string())?;
            let got = get_reward_deposit_history(&db, epoch, &addr).map_err(|e| e.to_string())?;
            prop_assert_eq!(
                (got.epoch, got.address, got.znn, got.qsr),
                (epoch, addr, znn, qsr)
            );

            let peh_key = get_pillar_epoch_history_entry_key(epoch, &name);
            let mut want = vec![PILLAR_EPOCH_HISTORY_KEY_PREFIX[0]];
            want.extend_from_slice(&epoch.to_le_bytes());
            want.extend_from_slice(name.as_bytes());
            prop_assert_eq!(&peh_key, &want);
            let other_epoch = epoch.wrapping_add(1 + g.range_u64(0..=7));
            for (e, w) in [(epoch, 7i64), (other_epoch, 9)] {
                PillarEpochHistory {
                    name: GoString::from(name.as_str()),
                    epoch: e,
                    give_block_reward_percentage: 1,
                    give_delegate_reward_percentage: 2,
                    produced_block_num: 3,
                    expected_block_num: 4,
                    weight: bi(w),
                }
                .save(&mut db)
                .map_err(|e| e.to_string())?;
            }
            let list = get_pillar_epoch_history_list(&db, epoch).map_err(|e| e.to_string())?;
            prop_assert_eq!(list.len(), 1);
            prop_assert_eq!(
                (list[0].epoch, list[0].name.as_bytes(), list[0].weight),
                (epoch, name.as_bytes(), bi(7))
            );

            let pet_key = get_pillar_epoch_terms_key(&name, epoch);
            let mut want = vec![PILLAR_EPOCH_TERMS_KEY_PREFIX[0]];
            want.extend_from_slice(Hash::new(name.as_bytes()).bytes());
            want.extend_from_slice(&epoch.to_be_bytes());
            prop_assert_eq!(&pet_key, &want);
            let mut epochs = g.vec_of(1..=6, |g| g.boundary_u64());
            for &e in &epochs {
                PillarEpochTerms {
                    name: GoString::from(name.as_str()),
                    effective_epoch: e,
                    give_block_reward_percentage: (e % 101) as u8,
                    give_delegate_reward_percentage: 0,
                }
                .save(&mut db)
                .map_err(|e| e.to_string())?;
            }
            epochs.sort_unstable();
            epochs.dedup();
            let terms = get_pillar_epoch_terms_list(&db, &name).map_err(|e| e.to_string())?;
            let got: Vec<u64> = terms.iter().map(|t| t.effective_epoch).collect();
            prop_assert_eq!(got, epochs);
            prop_assert!(terms.iter().all(|t| t.name.as_bytes() == name.as_bytes()
                && t.give_block_reward_percentage == (t.effective_epoch % 101) as u8));
            Ok(())
        });
    }

    /// #269 (`f7c24a7e`, PR #236): per-entity getters iterate ONLY the queried entity's sub-range,
    /// visit exactly its rows, and sum only active entries.
    #[test]
    fn prop_per_entity_sub_range_isolation() {
        check_prop("prop_per_entity_sub_range_isolation", |g| {
            // One storage per embedded contract (stake/fusion both use prefix `[1]`).
            let (mut stake_db, mut liq_db, mut plasma_db, mut vote_db) =
                (MemKv::new(), MemKv::new(), MemKv::new(), MemKv::new());
            let n_entities = g.range_usize(2..=5);
            let owners: Vec<Address> = (0..n_entities).map(|i| make_address(i as u8 + 1)).collect();
            let vote_ids: Vec<Hash> = (0..n_entities).map(|i| make_hash(i as u8 + 1)).collect();
            let mut stake_rows = vec![(0usize, I512::ZERO, I512::ZERO); n_entities];
            let mut liq_rows = stake_rows.clone();
            let mut fuse_rows = vec![(0usize, I512::ZERO); n_entities];
            let mut vote_rows = vec![0usize; n_entities];
            for idx in 0..n_entities {
                for k in 0..g.range_usize(0..=4) {
                    let id = Hash::new(&[idx as u8, k as u8]);
                    let (amount, weighted) = (bi(g.u64()), bi(g.u64()));
                    let revoke_time = if g.bool() { 0 } else { 1 + k as i64 };
                    StakeInfo {
                        amount,
                        weighted_amount: weighted,
                        start_time: 0,
                        revoke_time,
                        expiration_time: 1,
                        stake_address: owners[idx],
                        id,
                    }
                    .save(&mut stake_db)
                    .map_err(|e| e.to_string())?;
                    LiquidityStakeEntry {
                        amount,
                        token_standard: ZenonTokenStandard::ZERO,
                        weighted_amount: weighted,
                        start_time: 0,
                        revoke_time,
                        expiration_time: 1,
                        stake_address: owners[idx],
                        id,
                    }
                    .save(&mut liq_db)
                    .map_err(|e| e.to_string())?;
                    FusionInfo {
                        owner: owners[idx],
                        id,
                        amount,
                        expiration_height: 1,
                        beneficiary: owners[idx],
                    }
                    .save(&mut plasma_db)
                    .map_err(|e| e.to_string())?;
                    PillarVote {
                        id: vote_ids[idx],
                        name: GoString::from(format!("p{idx}-{k}")),
                        vote: VOTE_YES,
                    }
                    .save(&mut vote_db)
                    .map_err(|e| e.to_string())?;
                    for rows in [&mut stake_rows[idx], &mut liq_rows[idx]] {
                        rows.0 += 1;
                        if revoke_time == 0 {
                            rows.1 = rows.1.checked_add(amount).unwrap();
                            rows.2 = rows.2.checked_add(weighted).unwrap();
                        }
                    }
                    fuse_rows[idx].0 += 1;
                    fuse_rows[idx].1 = fuse_rows[idx].1.checked_add(amount).unwrap();
                    vote_rows[idx] += 1;
                }
            }
            let target = g.choose_index(n_entities);

            let w = CountingDb::new(&stake_db);
            let (list, total, weighted) =
                get_stake_list_by_address(&w, owners[target]).map_err(|e| e.to_string())?;
            prop_assert_eq!(w.count(), stake_rows[target].0);
            prop_assert!(list
                .iter()
                .all(|s| s.stake_address == owners[target] && s.revoke_time == 0));
            prop_assert_eq!(
                (total, weighted),
                (stake_rows[target].1, stake_rows[target].2)
            );

            let w = CountingDb::new(&liq_db);
            let (list, total, weighted) = get_liquidity_stake_list_by_address(&w, owners[target])
                .map_err(|e| e.to_string())?;
            prop_assert_eq!(w.count(), liq_rows[target].0);
            prop_assert!(list
                .iter()
                .all(|s| s.stake_address == owners[target] && s.revoke_time == 0));
            prop_assert_eq!((total, weighted), (liq_rows[target].1, liq_rows[target].2));

            let w = CountingDb::new(&plasma_db);
            let (list, fused) =
                get_fusion_info_list_by_owner(&w, owners[target]).map_err(|e| e.to_string())?;
            prop_assert_eq!(w.count(), fuse_rows[target].0);
            prop_assert_eq!((list.len(), fused), fuse_rows[target]);

            let w = CountingDb::new(&vote_db);
            let votes = get_all_pillar_votes(&w, vote_ids[target]).map_err(|e| e.to_string())?;
            prop_assert_eq!(w.count(), vote_rows[target]);
            prop_assert_eq!(votes.len(), vote_rows[target]);
            prop_assert!(votes.iter().all(|v| v.id == vote_ids[target]));
            Ok(())
        });
    }

    /// #261/#262 (`b40c46a9`, `8d66789e`): tombstoned (empty-valued) rows are skipped by collection
    /// readers. Bridge request scans follow go-zenon-v1 `ScanWrapTokenRequests` and
    /// `ScanUnwrapTokenRequests`: a key without room for an id is no request, a wrap request
    /// without a value fails the scan, and the id is the end of the key whatever its height is.
    #[test]
    fn prop_tombstones_skipped_and_bridge_scans_match_v1() {
        check_prop("prop_tombstones_and_bridge_scans", |g| {
            let mut mem = MemKv::new();
            let backers: Vec<Address> = (0..g.range_usize(1..=6))
                .map(|i| make_address(i as u8 + 1))
                .collect();
            let mut live = HashSet::new();
            for b in &backers {
                if g.bool() {
                    DelegationInfo {
                        backer: *b,
                        name: GoString::from("pillar"),
                    }
                    .save(&mut mem)
                    .map_err(|e| e.to_string())?;
                    live.insert(*b);
                } else {
                    mem.put(&get_delegation_info_key(*b), &[])
                        .map_err(|e| e.to_string())?;
                }
            }
            let got: HashSet<Address> = get_delegations_list(&mem)
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|d| d.backer)
                .collect();
            prop_assert_eq!(got, live);

            let mut db = MemKv::new();
            let id = rand_hash(g);
            let height = g.u64();
            let key = get_wrap_token_request_key(height, id);
            let mode = g.range_u64(0..=2);
            match mode {
                0 => db.put(&key, &[]).map_err(|e| e.to_string())?,
                1 => db
                    .put(&key[..g.range_usize(1..=HASH_SIZE)], &[1])
                    .map_err(|e| e.to_string())?,
                _ => db.put(&key, &[1]).map_err(|e| e.to_string())?,
            }
            let mut seen = Vec::new();
            let res = scan_wrap_token_requests::<DefinitionError, _, _>(
                &db,
                || Ok(()),
                |key, _| {
                    seen.push(key[key.len() - HASH_SIZE..].to_vec());
                    Ok(())
                },
            );
            match mode {
                0 => prop_assert!(matches!(
                    res,
                    Err(DefinitionError::Vm(VmError::DataNonExistent))
                )),
                1 => prop_assert!(res.is_ok() && seen.is_empty()),
                _ => prop_assert!(res.is_ok() && seen == [id.bytes().to_vec()]),
            }

            let mut db = MemKv::new();
            let ukey = get_unwrap_token_request_key(id, g.u32());
            let cut = g.range_usize(1..=ukey.len() - 1);
            db.put(&ukey[..cut], &[1]).map_err(|e| e.to_string())?;
            db.put(&ukey, &[]).map_err(|e| e.to_string())?;
            let mut visited = 0;
            let res = scan_unwrap_token_requests::<DefinitionError, _, _>(
                &db,
                || Ok(()),
                |_, _| {
                    visited += 1;
                    Ok(())
                },
            );
            prop_assert!(res.is_ok() && visited == 0);
            Ok(())
        });
    }
}

#[test]
fn test_fallible_definitions_propagate_kv_io_corrupt_and_abi_errors() {
    struct FailingKv {
        corrupt: bool,
        fail_in_item: bool,
    }

    impl FailingKv {
        fn err(&self) -> KvError {
            if self.corrupt {
                KvError::Corrupt("injected corrupt page".to_owned())
            } else {
                KvError::Io("injected io error".to_owned())
            }
        }
    }

    impl KvRead for FailingKv {
        fn get(&self, _key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            Err(self.err())
        }

        fn has(&self, _key: &[u8]) -> Result<bool, KvError> {
            Err(self.err())
        }

        fn iter_prefix<'a>(&'a self, _prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            if self.fail_in_item {
                Ok(Box::new(std::iter::once(Err(self.err()))))
            } else {
                Err(self.err())
            }
        }
    }

    impl KvWrite for FailingKv {
        fn put(&mut self, _key: &[u8], _value: &[u8]) -> Result<(), KvError> {
            Err(self.err())
        }

        fn delete(&mut self, _key: &[u8]) -> Result<(), KvError> {
            Err(self.err())
        }
    }

    let proj = Project {
        id: make_hash(1),
        owner: make_address(1),
        name: GoString::from("p"),
        description: GoString::new(),
        url: GoString::new(),
        znn_funds_needed: I512::ZERO,
        qsr_funds_needed: I512::ZERO,
        creation_timestamp: 0,
        last_update_timestamp: 0,
        status: VOTING_STATUS,
        phase_ids: Vec::new(),
    };
    let phase = Phase {
        id: make_hash(2),
        project_id: proj.id,
        name: GoString::from("ph"),
        description: GoString::new(),
        url: GoString::new(),
        znn_funds_needed: I512::ZERO,
        qsr_funds_needed: I512::ZERO,
        creation_timestamp: 0,
        accepted_timestamp: 0,
        status: VOTING_STATUS,
    };
    let vote = PillarVote {
        id: proj.id,
        name: GoString::from("pillar"),
        vote: VOTE_YES,
    };
    let vh = VotableHash {
        id: proj.id,
        exists: true,
    };
    let sentinel = SentinelInfo {
        owner: make_address(2),
        registration_timestamp: 1,
        revoke_timestamp: 0,
        znn_amount: I512::ZERO,
        qsr_amount: I512::ZERO,
    };
    let spork = Spork {
        id: make_hash(3),
        name: GoString::from("s"),
        description: GoString::new(),
        activated: true,
        enforcement_height: 10,
    };

    for (corrupt, fail_in_item) in [(false, false), (true, false), (true, true)] {
        let mut db = FailingKv {
            corrupt,
            fail_in_item,
        };
        let check = |err: DefinitionError| match err {
            DefinitionError::Kv(KvError::Corrupt(_)) => assert!(corrupt),
            DefinitionError::Kv(KvError::Io(_)) => assert!(!corrupt),
            other => panic!("expected KvError Io/Corrupt, got {other:?}"),
        };

        check(proj.save(&mut db).unwrap_err());
        check(proj.delete(&mut db).unwrap_err());
        check(phase.save(&mut db).unwrap_err());
        check(phase.delete(&mut db).unwrap_err());
        check(get_project_list(&db).unwrap_err());
        check(get_project_entry(&db, proj.id).unwrap_err());
        check(get_phase_entry(&db, phase.id).unwrap_err());

        check(vote.save(&mut db).unwrap_err());
        check(vote.delete(&mut db).unwrap_err());
        check(get_all_pillar_votes(&db, proj.id).unwrap_err());
        check(get_pillar_vote(&db, proj.id, "pillar").unwrap_err());
        check(get_vote_breakdown(&db, proj.id).unwrap_err());
        check(get_vote_breakdown_for_pillars(&db, proj.id, None).unwrap_err());
        check(vh.save(&mut db).unwrap_err());
        check(vh.delete(&mut db).unwrap_err());

        check(sentinel.save(&mut db).unwrap_err());
        check(sentinel.delete(&mut db).unwrap_err());
        check(get_sentinel_info_by_owner(&db, sentinel.owner).unwrap_err());
        check(get_all_sentinel_info(&db).unwrap_err());
        check(iterate_sentinel_entries(&db, |_| Ok(())).unwrap_err());

        check(spork.save(&mut db).unwrap_err());
        check(get_spork_info_by_id(&db, spork.id).unwrap_err());
        check(get_all_sporks(&db).unwrap_err());
        check(read_all_sporks(&db).unwrap_err());

        check(Listing::networks().collect(&db).unwrap_err());
        check(get_all_liquidity_stake_entries(&db).unwrap_err());
    }

    // Malformed ABI payloads return Err(DefinitionError::Abi(_)) instead of panicking.
    let mut bad = MemKv::new();
    let garbage = [0xFFu8; 7];
    bad.put(&proj.key(), &garbage).unwrap();
    bad.put(&phase.key(), &garbage).unwrap();
    bad.put(&vote.key(), &garbage).unwrap();
    bad.put(&sentinel.key(), &garbage).unwrap();
    bad.put(&spork.key(), &garbage).unwrap();
    assert!(matches!(
        get_project_entry(&bad, proj.id),
        Err(DefinitionError::Abi(_))
    ));
    assert!(matches!(
        get_project_list(&bad),
        Err(DefinitionError::Abi(_))
    ));
    assert!(matches!(
        get_phase_entry(&bad, phase.id),
        Err(DefinitionError::Abi(_))
    ));
    assert!(matches!(
        get_pillar_vote(&bad, proj.id, "pillar"),
        Err(DefinitionError::Abi(_))
    ));
    assert!(matches!(
        get_all_pillar_votes(&bad, proj.id),
        Err(DefinitionError::Abi(_))
    ));
    assert!(matches!(
        get_sentinel_info_by_owner(&bad, sentinel.owner),
        Err(DefinitionError::Abi(_))
    ));
    assert!(matches!(
        get_all_sentinel_info(&bad),
        Err(DefinitionError::Abi(_))
    ));
    assert!(matches!(
        parse_spork_info(&garbage),
        Err(DefinitionError::Abi(_))
    ));
    assert!(matches!(
        get_spork_info_by_id(&bad, spork.id),
        Err(DefinitionError::Abi(_))
    ));
    assert!(matches!(get_all_sporks(&bad), Err(DefinitionError::Abi(_))));
}

/// go-zenon-v1 leaves nothing out: `GetLiquidityInfo`, `GetNetworkInfo` and
/// `ListLiquidityStakeEntries` fail on a part that does not decode, which stops the call. Only a
/// key of another length is passed over.
#[test]
fn a_part_that_does_not_decode_is_not_left_out() {
    let mut db = MemKv::new();
    LiquidityInfoVariable {
        administrator: make_address(1),
        is_halted: false,
        znn_reward: I512::ZERO,
        qsr_reward: I512::ZERO,
        token_tuples: vec![b"no tuple".to_vec()],
    }
    .save(&mut db)
    .unwrap();
    assert!(matches!(
        get_liquidity_info(&db),
        Err(DefinitionError::Abi(_))
    ));

    NetworkInfoVariable {
        network_class: 2,
        id: 1,
        name: GoString::from("n"),
        contract_address: GoString::from("c"),
        metadata: GoString::from("{}"),
        token_pairs: vec![b"no pair".to_vec()],
    }
    .save(&mut db)
    .unwrap();
    assert!(matches!(
        get_network_info_variable(&db, 2, 1),
        Err(DefinitionError::Abi(_))
    ));

    db.put(&[LIQUIDITY_STAKE_ENTRY_KEY_PREFIX[0], 0, 0], b"x")
        .unwrap();
    assert_eq!(get_all_liquidity_stake_entries(&db).unwrap(), Vec::new());
    let key = get_liquidity_stake_entry_key(make_hash(2), make_address(1));
    db.put(&key, b"no entry").unwrap();
    assert!(matches!(
        get_all_liquidity_stake_entries(&db),
        Err(DefinitionError::Abi(_))
    ));
}

/// The fees of a token add up modulo 2^256 (`abi_common.WrapAddUint256`).
#[test]
fn accumulated_bridge_fees_wrap() {
    let mut db = MemKv::new();
    let accumulated_fee = I512::from_uint(U512::P256).checked_add(bi(7)).unwrap();
    ZtsFeesInfo {
        token_standard: ZNN_TOKEN_STANDARD,
        accumulated_fee,
    }
    .save(&mut db)
    .unwrap();
    let stored = get_zts_fees_info_variable(&db, ZNN_TOKEN_STANDARD).unwrap();
    assert_eq!(stored.accumulated_fee, bi(7));
}

/// go-zenon-v1 looks at its context at the head of both loops: before it opens the iterator, skips
/// a key or refuses a value.
#[test]
fn bridge_scans_ask_whether_to_go_on_before_every_entry() {
    let wrap = get_wrap_token_request_key(1, make_hash(1));
    let unwrap = get_unwrap_token_request_key(make_hash(1), 1);
    // Keys that are too short to be a request, values that are missing, and no entry at all.
    for (entries, checks) in [
        (vec![(&wrap[..9], &[1][..]), (&unwrap[..9], &[1])], 2),
        (vec![(&wrap[..], &[][..]), (&unwrap[..], &[])], 2),
        (vec![], 1),
    ] {
        let mut db = MemKv::new();
        for (key, value) in entries {
            db.put(key, value).unwrap();
        }
        let visit = |key: &[u8], _: &[u8]| panic!("visited {key:?}");
        for last in 1..=checks {
            let mut asked = [0, 0];
            let mut check = |scan: usize| {
                asked[scan] += 1;
                match asked[scan] == last {
                    true => Err(DefinitionError::MalformedRequestKey),
                    false => Ok(()),
                }
            };
            for end in [
                scan_wrap_token_requests(&db, || check(0), visit),
                scan_unwrap_token_requests(&db, || check(1), visit),
            ] {
                assert!(
                    matches!(end, Err(DefinitionError::MalformedRequestKey)),
                    "at check {last} of {checks}: {end:?}"
                );
            }
        }
    }
}

/// Port of Go `TestLUP65ABIHeaderExtractorsMatchFullUnpack`: what is read from a request that is not
/// decoded is what decoding it gives, also if the unused part of a word is not zero.
#[test]
fn heads_of_bridge_requests_are_what_decoding_gives() {
    let same_wrap = |key: &[u8], value: &[u8]| {
        let request = parse_wrap_token_request(key, value).unwrap();
        let head = peek_wrap_token_request(key, value).unwrap();
        assert_eq!(head.id, request.id);
        assert_eq!(
            head.creation_momentum_height,
            request.creation_momentum_height
        );
        assert_eq!(head.is_signed, !request.signature.is_empty());
    };
    let same_unwrap = |key: &[u8], value: &[u8]| {
        let request = parse_unwrap_token_request(key, value).unwrap();
        let head = peek_unwrap_token_request(key, value).unwrap();
        assert_eq!(
            (
                head.registration_momentum_height,
                head.transaction_hash,
                head.log_index
            ),
            (
                request.registration_momentum_height,
                request.transaction_hash,
                request.log_index
            ),
        );
        assert_eq!(
            (head.network_class, head.chain_id, head.to_address),
            (request.network_class, request.chain_id, request.to_address),
        );
        assert_eq!(head.token_address, request.token_address.as_bytes());
    };
    for (height, text) in [(0, ""), (u64::MAX, ""), (12_345, "deadbeef"), (42, "0x")] {
        let mut db = MemKv::new();
        let wrap = WrapTokenRequest {
            network_class: 2,
            chain_id: 1,
            id: make_hash(3),
            to_address: GoString::from("0xabab"),
            token_standard: ZNN_TOKEN_STANDARD,
            token_address: GoString::from("0x1111"),
            amount: bi(100),
            fee: bi(1),
            signature: GoString::from(text),
            creation_momentum_height: height,
        };
        wrap.save(&mut db).unwrap();
        let unwrap = UnwrapTokenRequest {
            registration_momentum_height: height,
            network_class: 2,
            chain_id: 7,
            transaction_hash: make_hash(4),
            log_index: 256,
            to_address: Address::from_bytes(&[5; ADDRESS_SIZE]).unwrap(),
            token_address: GoString::from(text),
            token_standard: ZNN_TOKEN_STANDARD,
            amount: bi(500),
            signature: GoString::from("sig"),
            redeemed: 0,
            revoked: 0,
        };
        unwrap.save(&mut db).unwrap();
        let (wrap_key, unwrap_key) = (wrap.key(), unwrap.key());
        let wrap = db.get(&wrap_key).unwrap().unwrap();
        let unwrap = db.get(&unwrap_key).unwrap().unwrap();
        same_wrap(&wrap_key, &wrap);
        same_unwrap(&unwrap_key, &unwrap);
        let mut dirty = wrap.clone();
        dirty[8 * WORD_SIZE] = 0xff;
        same_wrap(&wrap_key, &dirty);
        let mut dirty = unwrap.clone();
        for word in 0..4 {
            dirty[word * WORD_SIZE] = 0xff;
        }
        same_unwrap(&unwrap_key, &dirty);

        // Nothing is made of what cannot be decoded, wherever it is cut off or broken.
        assert!(peek_wrap_token_request(&wrap_key[..9], &wrap).is_none());
        assert!(peek_unwrap_token_request(&unwrap_key[..36], &unwrap).is_none());
        // Nor of what has too few words, though its text is there.
        for words in 0..12 {
            let value = vec![0; words * WORD_SIZE];
            assert_eq!(
                peek_wrap_token_request(&wrap_key, &value).is_some(),
                parse_wrap_token_request(&wrap_key, &value).is_ok(),
                "{words} words"
            );
            assert_eq!(
                peek_unwrap_token_request(&unwrap_key, &value).is_some(),
                parse_unwrap_token_request(&unwrap_key, &value).is_ok(),
                "{words} words"
            );
        }
        for (at, value) in [(7, &wrap), (4, &unwrap)] {
            let peeks = |value: &[u8]| match at {
                7 => peek_wrap_token_request(&wrap_key, value).is_some(),
                _ => peek_unwrap_token_request(&unwrap_key, value).is_some(),
            };
            let head = if at == 7 { 9 } else { 10 } * WORD_SIZE;
            for len in [0, 32, head - 1, head] {
                assert!(!peeks(&value[..len]), "{len} bytes");
            }
            let offset = at * WORD_SIZE;
            let mut broken = value.clone();
            broken[offset] = 1;
            assert!(!peeks(&broken), "an offset beyond everything");
            let text = value[offset + 31] as usize | (value[offset + 30] as usize) << 8;
            let mut broken = value.clone();
            broken[text + 29] = 1;
            assert!(!peeks(&broken), "a text longer than the rest");
        }
    }
}
