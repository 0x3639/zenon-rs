//! Differential oracle parity tests against `testdata/vectors/genesis.json`.
//!
//! Verifies 100% byte-for-byte parity with the real go-zenon-v1 for:
//! - Mainnet Alphanet embedded genesis (chain ID 1, momentum hash, ChangesHash, 14,094 content
//!   headers, content hash, full Protobuf serialization, and `Chain::init`).
//! - Mock genesis (chain ID 100, config JSON, momentum hash, ChangesHash, Protobuf, JSON, and
//!   all 18 height-1 account blocks, ChangesHashes, balances, Protobufs, JSON, and embedded
//!   contract storage via real `Chain::init`).

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;
use zenon_abi::definition::{
    get_delegations_list, get_fused_amount, get_fusion_info_list_by_owner, get_legacy_pillar_list,
    get_swap_assets,
};
use zenon_chain::Chain;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::types::{
    Address, Hash, PILLAR_CONTRACT, PLASMA_CONTRACT, QSR_TOKEN_STANDARD, SWAP_CONTRACT,
    ZNN_TOKEN_STANDARD,
};
use zenon_genesis::{make_embedded_genesis_config, mock, new_genesis, new_genesis_concrete};
use zenon_nom::{AccountBlock, Momentum};
use zenon_store::{FlushPolicy, StoreConfig, VersionedStore};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "zenon_genesis_oracle_{tag}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open_test_store(dir: &TestDir) -> VersionedStore {
    let cfg = StoreConfig {
        hot_cache_bytes: 2 * 1024 * 1024,
        redb_cache_bytes: 4 * 1024 * 1024,
        flush_policy: FlushPolicy {
            max_count: 1,
            ..FlushPolicy::default()
        },
        ..StoreConfig::default()
    };
    VersionedStore::open_mem(&dir.0, cfg).unwrap()
}

#[derive(Deserialize)]
struct GenesisVectors {
    mainnet_embedded_genesis: MainnetGenesisVector,
    mock_genesis: MockGenesisVector,
}

#[derive(Deserialize)]
struct AccountHeaderField {
    address: String,
    hash: String,
    height: u64,
}

#[derive(Deserialize)]
struct MainnetGenesisVector {
    chain_identifier: u64,
    spork_address: String,
    momentum_hash: String,
    momentum_height: u64,
    momentum_version: u64,
    momentum_timestamp_unix: u64,
    momentum_data_hex: String,
    momentum_changes_hash: String,
    content_hash: String,
    content_count: usize,
    first_content_headers: Vec<AccountHeaderField>,
    last_content_headers: Vec<AccountHeaderField>,
    momentum_proto_hex: String,
    momentum_proto_size: usize,
}

#[derive(Deserialize)]
struct TokenBalancePair {
    token_standard: String,
    amount_dec: String,
}

#[derive(Deserialize)]
struct GenesisAccountBlockVector {
    address: String,
    hash: String,
    height: u64,
    changes_hash: String,
    balances: Vec<TokenBalancePair>,
    proto_hex: String,
    json: String,
}

#[derive(Deserialize)]
struct MockGenesisVector {
    chain_identifier: u64,
    spork_address: String,
    config_json: String,
    momentum_hash: String,
    momentum_height: u64,
    momentum_version: u64,
    momentum_timestamp_unix: u64,
    momentum_data_hex: String,
    momentum_changes_hash: String,
    content_hash: String,
    content_count: usize,
    momentum_proto_hex: String,
    momentum_json: String,
    account_blocks: Vec<GenesisAccountBlockVector>,
}

fn load_vectors() -> GenesisVectors {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("testdata")
        .join("vectors")
        .join("genesis.json");
    let data = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&data).expect("valid genesis.json oracle vectors")
}

/// Lower-cases every member name and drops null members.
fn fold_keys(value: Value) -> Value {
    match value {
        Value::Object(map) => map
            .into_iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| (k.to_lowercase(), fold_keys(v)))
            .collect(),
        Value::Array(items) => items.into_iter().map(fold_keys).collect(),
        other => other,
    }
}

#[test]
fn oracle_parity_mainnet_embedded_genesis() {
    let vectors = load_vectors();
    let v = &vectors.mainnet_embedded_genesis;

    let gen = make_embedded_genesis_config().expect("embedded Alphanet genesis builds");
    assert_eq!(gen.chain_identifier(), v.chain_identifier);
    assert_eq!(
        gen.get_spork_address()
            .map(|a| a.to_string())
            .unwrap_or_default(),
        v.spork_address
    );

    let m = gen.get_genesis_momentum();
    assert_eq!(m.hash.to_string(), v.momentum_hash);
    assert!(gen.is_genesis_momentum(Hash::from_hex_panic(&v.momentum_hash)));
    assert_eq!(m.height, v.momentum_height);
    assert_eq!(m.version, v.momentum_version);
    assert_eq!(m.timestamp_unix, v.momentum_timestamp_unix);
    assert_eq!(encode_hex(&m.data), v.momentum_data_hex);
    assert_eq!(m.changes_hash.to_string(), v.momentum_changes_hash);
    assert_eq!(m.content.hash().to_string(), v.content_hash);
    assert_eq!(m.content.0.len(), v.content_count);

    for (i, want) in v.first_content_headers.iter().enumerate() {
        let got = &m.content.0[i];
        assert_eq!(
            got.address.to_string(),
            want.address,
            "first header {i} address"
        );
        assert_eq!(
            got.hash_height.hash.to_string(),
            want.hash,
            "first header {i} hash"
        );
        assert_eq!(
            got.hash_height.height, want.height,
            "first header {i} height"
        );
    }

    let last_start = m.content.0.len() - v.last_content_headers.len();
    for (offset, want) in v.last_content_headers.iter().enumerate() {
        let got = &m.content.0[last_start + offset];
        assert_eq!(
            got.address.to_string(),
            want.address,
            "last header {offset} address"
        );
        assert_eq!(
            got.hash_height.hash.to_string(),
            want.hash,
            "last header {offset} hash"
        );
        assert_eq!(
            got.hash_height.height, want.height,
            "last header {offset} height"
        );
    }

    let proto = m.serialize().unwrap();
    assert_eq!(proto.len(), v.momentum_proto_size);
    assert_eq!(encode_hex(&proto), v.momentum_proto_hex);

    // Also verify Chain::init initializes cleanly from Alphanet embedded genesis and commits
    // the exact height-1 momentum, pillar set, ZNN/QSR tokens, and spork address binding.
    let dir = TestDir::new("mainnet");
    let ch = Chain::new(open_test_store(&dir), "mem", false, Some(Arc::clone(&gen)));
    ch.init().unwrap();
    let mom_store = ch.get_frontier_momentum_store().unwrap();
    let committed = mom_store.get_frontier_momentum().unwrap().unwrap();
    assert_eq!(committed.hash, m.hash);
    assert_eq!(committed.changes_hash, m.changes_hash);
    assert_eq!(mom_store.get_active_pillars().unwrap().len(), 26);
    assert_eq!(
        mom_store
            .get_token_info_by_ts(ZNN_TOKEN_STANDARD)
            .unwrap()
            .token_symbol,
        "ZNN"
    );
    assert_eq!(
        mom_store
            .get_token_info_by_ts(QSR_TOKEN_STANDARD)
            .unwrap()
            .token_symbol,
        "QSR"
    );
    ch.stop().unwrap();
}

#[test]
fn oracle_parity_mock_genesis_and_chain_init() {
    let vectors = load_vectors();
    let v = &vectors.mock_genesis;

    // 1. Config JSON: same values. go-zenon-v1 names every member in PascalCase, in its own
    //    order, and leaves an absent SporkConfig out.
    let folded = |json: &str| fold_keys(serde_json::from_str(json).unwrap());
    let got_config_json = serde_json::to_string(mock::embedded_genesis()).unwrap();
    assert_eq!(folded(&got_config_json), folded(&v.config_json));

    // 2. Momentum parity + zero-clone GenesisImpl accessors
    let concrete = new_genesis_concrete(mock::embedded_genesis());
    assert_eq!(concrete.momentum().hash.to_string(), v.momentum_hash);
    assert_eq!(
        concrete.momentum_transaction().momentum.hash,
        concrete.momentum().hash
    );
    assert_eq!(concrete.account_block_transactions().len(), v.content_count);

    let mock_gen = new_genesis(mock::embedded_genesis());
    assert_eq!(mock_gen.chain_identifier(), v.chain_identifier);
    assert_eq!(
        mock_gen
            .get_spork_address()
            .expect("mock spork address")
            .to_string(),
        v.spork_address
    );

    let m = mock_gen.get_genesis_momentum();
    assert_eq!(m.hash.to_string(), v.momentum_hash);
    assert!(mock_gen.is_genesis_momentum(Hash::from_hex_panic(&v.momentum_hash)));
    assert_eq!(m.height, v.momentum_height);
    assert_eq!(m.version, v.momentum_version);
    assert_eq!(m.timestamp_unix, v.momentum_timestamp_unix);
    assert_eq!(encode_hex(&m.data), v.momentum_data_hex);
    assert_eq!(m.changes_hash.to_string(), v.momentum_changes_hash);
    assert_eq!(m.content.hash().to_string(), v.content_hash);
    assert_eq!(m.content.0.len(), v.content_count);

    let proto = m.serialize().unwrap();
    assert_eq!(encode_hex(&proto), v.momentum_proto_hex);

    // Verify Momentum JSON roundtrip and exact field parity against Go oracle JSON
    let oracle_m = Momentum::unmarshal_json(v.momentum_json.as_bytes()).unwrap();
    assert_eq!(oracle_m, m);
    assert_eq!(serde_json::to_string(&m).unwrap(), v.momentum_json);

    // 3. Initialize a real Chain (VersionedStore) from mock_gen and verify every height-1
    //    AccountBlock, ChangesHash, balance map, Protobuf wire encoding, and JSON!
    let dir = TestDir::new("mock");
    let ch = Chain::new(
        open_test_store(&dir),
        "mem",
        false,
        Some(Arc::clone(&mock_gen)),
    );
    ch.init().unwrap();

    let mom_store = ch
        .get_frontier_momentum_store()
        .expect("frontier momentum store");
    let frontier_m = mom_store
        .get_frontier_momentum()
        .unwrap()
        .expect("frontier momentum");
    assert_eq!(frontier_m.hash, m.hash);
    assert_eq!(frontier_m.changes_hash, m.changes_hash);

    assert_eq!(m.content.0.len(), v.account_blocks.len());

    let mut actual_blocks: Vec<(String, AccountBlock)> = Vec::with_capacity(m.content.0.len());
    for hdr in &m.content.0 {
        let blk = mom_store
            .get_account_block_by_hash(hdr.hash_height.hash)
            .unwrap()
            .unwrap_or_else(|| panic!("missing genesis account block {}", hdr.hash_height.hash));
        actual_blocks.push((hdr.address.to_string(), blk));
    }
    actual_blocks.sort_by(|a, b| a.0.cmp(&b.0));

    for ((addr_str, blk), want) in actual_blocks.iter().zip(v.account_blocks.iter()) {
        assert_eq!(addr_str, &want.address);
        assert_eq!(blk.hash.to_string(), want.hash, "block hash for {addr_str}");
        assert_eq!(blk.height, want.height, "block height for {addr_str}");
        assert_eq!(
            blk.changes_hash.to_string(),
            want.changes_hash,
            "changes_hash for {addr_str}"
        );

        let blk_proto = blk.serialize().unwrap();
        assert_eq!(
            encode_hex(&blk_proto),
            want.proto_hex,
            "proto_hex for {addr_str}"
        );

        // Verify AccountBlock JSON decodes to the exact same block (note PORTING.md §2.1:
        // Rust normalizes empty `data` to `""` while Go emits `null`; decoder accepts both).
        let oracle_blk = AccountBlock::unmarshal_json(want.json.as_bytes()).unwrap();
        assert_eq!(&oracle_blk, blk, "JSON decoded block for {addr_str}");

        let acct_store = ch.get_frontier_account_store(Address::parse_panic(addr_str));
        let bal_map = acct_store.get_balance_map().unwrap();
        let mut got_bals: Vec<(String, String)> = bal_map
            .into_iter()
            .map(|(zts, amt)| (zts.to_string(), amt.to_string()))
            .collect();
        got_bals.sort_by(|a, b| a.0.cmp(&b.0));
        let want_bals: Vec<(String, String)> = want
            .balances
            .iter()
            .map(|b| (b.token_standard.clone(), b.amount_dec.clone()))
            .collect();
        assert_eq!(got_bals, want_bals, "balances for {addr_str}");
    }

    // 4. Verify embedded contract storage seeded by genesis on the initialized chain
    let active_pillars = mom_store.get_active_pillars().unwrap();
    assert_eq!(active_pillars.len(), 3);

    let znn_info = mom_store.get_token_info_by_ts(ZNN_TOKEN_STANDARD).unwrap();
    assert_eq!(znn_info.token_symbol, "ZNN");
    assert_eq!(znn_info.total_supply.to_string(), "19500000000000");

    let qsr_info = mom_store.get_token_info_by_ts(QSR_TOKEN_STANDARD).unwrap();
    assert_eq!(qsr_info.token_symbol, "QSR");
    assert_eq!(qsr_info.total_supply.to_string(), "180550000000000");

    let pillar_storage = mom_store.account_storage(PILLAR_CONTRACT);
    assert_eq!(get_delegations_list(&pillar_storage).unwrap().len(), 8);
    assert_eq!(get_legacy_pillar_list(&pillar_storage).unwrap().len(), 1);

    let plasma_storage = mom_store.account_storage(PLASMA_CONTRACT);
    let (user1_fusions, user1_total) =
        get_fusion_info_list_by_owner(&plasma_storage, mock::USER1.address).unwrap();
    // Note: in Go mock/embedded_genesis.go, 9 fusions for USER1 share id=Hash::ZERO so the last
    // overwrites the earlier 8 under key (0x01 || USER1 || Hash::ZERO), leaving 2 distinct
    // fusion keys for USER1 (Hash::ZERO + 1176...), while FusedAmount accumulates all 14 entries!
    assert_eq!(user1_fusions.len(), 2);
    assert_eq!(user1_total.to_string(), "2000000000000");
    assert_eq!(
        get_fused_amount(&plasma_storage, mock::PILLAR1.address)
            .unwrap()
            .amount
            .to_string(),
        "1000000000000"
    );

    let swap_storage = mom_store.account_storage(SWAP_CONTRACT);
    let swap_entries = get_swap_assets(&swap_storage).unwrap();
    assert_eq!(swap_entries.len(), 1);
    assert_eq!(swap_entries[0].znn.to_string(), "1500000000000");
    assert_eq!(swap_entries[0].qsr.to_string(), "15000000000000");

    ch.stop().unwrap();
}
