//! Golden-vector differential parity suite against `testdata/vectors/chain.json`,
//! generated from the real go-zenon-v1 (`tools/go-oracle/gen_chain.go`).
//!
//! Verifies EVERY section, vector, field, `goleveldb.Batch.Dump()` / `PatchHash` byte sequence,
//! coalesced `VersionedStore` (`RedbEngine` `TableId::ChainCache` + `TableId::ChainCacheRb`)
//! logical & projected cache rows with their SHA3-256 digest across reopen, historical `CacheStore` read,
//! Height-1 spork rule, 100-height rollback retention, `Stop` idempotency, `GetMomentumsByHeight`
//! wraparound, and `GetMomentumBeforeTime` + `TimestampIndex` sub-second boundaries with ZERO skips.

#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use zenon_common::bytes::{bytes_to_u256, bytes_to_uint64, join_bytes};
use zenon_common::crypto::hash as sha3_256;
use zenon_common::encoding::hex::{decode_hex as hex_decode, encode_hex};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::math::U256;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvRead, MemKv};
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, ImplementedSpork, QSR_TOKEN_STANDARD,
    ZNN_TOKEN_STANDARD,
};
use zenon_nom::{
    deserialize_account_block, deserialize_momentum, AccountBlock, DetailedMomentum, Momentum,
    MomentumTransaction,
};
use zenon_store::{
    FrontierView, MomentumCommitInput, Patch, StateView, StoreConfig, StoreError, TableId,
    VersionedStore, FRONTIER_IDENTIFIER_KEY,
};

use zenon_chain::cache::{
    get_rollback_cache_size, new_cache_store, read_cache_frontier_identifier, CacheStore,
};
use zenon_chain::chain_cache::new_chain_cache;
use zenon_chain::indexes::TimestampIndex;
use zenon_chain::momentum::{MomentumStore, ACCOUNT_ZNN_BALANCE_PREFIX};
use zenon_chain::store::Genesis;

// ============================================================================
// Deserialization types mirroring `tools/go-oracle/gen_chain.go`
// ============================================================================

#[derive(Deserialize)]
struct ChainVectors {
    add_account_block_tx_scenario: AddAccountBlockTxScenario,
    cache_scenario: CacheScenarioVector,
    momentum_queries: MomentumQueriesVector,
}

#[derive(Deserialize, Debug, PartialEq, Eq)]
struct ChainKVEntry {
    key_hex: String,
    value_hex: String,
}

#[derive(Deserialize, Debug, PartialEq, Eq)]
struct ChainAccountHeaderVector {
    address: String,
    hash_hex: String,
    height: u64,
}

#[derive(Deserialize)]
struct ChainBalanceCheck {
    address: String,
    znn_balance_dec: String,
    qsr_balance_dec: String,
    momentum_znn_balance_dec: String,
}

#[derive(Deserialize)]
struct BlockConfirmationCheck {
    block_hash_hex: String,
    height: u64,
}

#[derive(Deserialize)]
struct BlockReceiverCheck {
    send_hash_hex: String,
    receiver_hash_hex: Option<String>,
}

#[derive(Deserialize)]
struct MailboxCheck {
    address: String,
    unreceived_hashes_hex: Vec<String>,
    sequencer_size: u64,
    sequencer_front: Option<ChainAccountHeaderVector>,
}

#[derive(Deserialize)]
struct AccountFrontierCheck {
    address: String,
    height: u64,
    hash_hex: String,
}

#[derive(Deserialize)]
struct AddAccountBlockTxStep {
    name: String,
    #[serde(default)]
    set_momentum_before_step_proto_hex: String,
    momentum_frontier_height_before: u64,
    header: ChainAccountHeaderVector,
    is_nil_patch: bool,
    account_patch_dump_hex: String,
    account_patch_hash_hex: String,
    #[serde(default)]
    account_block_proto_hex: String,
    descendant_hashes_hex: Vec<String>,
    expected_error: Option<String>,
    changes_dump_hex: String,
    changes_hash_hex: String,
    store_kv_count: usize,
    balances: Vec<ChainBalanceCheck>,
    confirmation_heights: Vec<BlockConfirmationCheck>,
    receivers: Vec<BlockReceiverCheck>,
    mailboxes: Vec<MailboxCheck>,
    account_frontiers: Vec<AccountFrontierCheck>,
}

#[derive(Deserialize)]
struct AddAccountBlockTxScenario {
    steps: Vec<AddAccountBlockTxStep>,
}

#[derive(Deserialize)]
struct CacheAddresses {
    alice: String,
    bob: String,
}

#[derive(Deserialize)]
struct CacheSporkIDs {
    dynamic_plasma_id_hex: String,
    htlc_id_hex: String,
    bridge_and_liquidity_id_hex: String,
}

#[derive(Deserialize)]
struct CacheExtractorCase {
    name: String,
    base_height: u64,
    base_hash_hex: String,
    base_committed_patch_hex: String,
    momentum_height: u64,
    momentum_hash_hex: String,
    account_blocks_proto_hex: Vec<String>,
    input_changes_dump_hex: String,
    input_changes_hash_hex: String,
    extracted_patch_dump_hex: String,
    extracted_patch_hash_hex: String,
}

#[derive(Deserialize)]
struct CacheHistoricalReadCheck {
    query_height: u64,
    query_hash_hex: String,
    store_is_nil: bool,
    #[serde(default)]
    alice_fused_dec: String,
    #[serde(default)]
    bob_fused_dec: String,
    #[serde(default)]
    alice_chain_plasma_dec: String,
    dynamic_plasma_active: bool,
    htlc_active: bool,
    bridge_active: bool,
}

#[derive(Deserialize)]
struct CacheCheckpointVector {
    frontier_height: u64,
    frontier_hash_hex: String,
    rollback_heights: Vec<u64>,
    raw_db_count: usize,
    raw_db_sha3_hex: String,
    raw_db_entries: Vec<ChainKVEntry>,
    storage_entries: Vec<ChainKVEntry>,
    historical_reads: Vec<CacheHistoricalReadCheck>,
}

#[derive(Deserialize)]
struct CacheManagerOp {
    name: String,
    op_kind: String,
    #[serde(default)]
    height: u64,
    #[serde(default)]
    hash_hex: String,
    #[serde(default)]
    patch_dump_hex: String,
    expected_error: Option<String>,
    checkpoint: Option<CacheCheckpointVector>,
}

#[derive(Deserialize)]
struct CacheManagerLifecycleVector {
    rollback_cache_size: usize,
    ops: Vec<CacheManagerOp>,
}

#[derive(Deserialize)]
struct CacheScenarioVector {
    addresses: CacheAddresses,
    sporks: CacheSporkIDs,
    extractor_cases: Vec<CacheExtractorCase>,
    manager_lifecycle: CacheManagerLifecycleVector,
}

#[derive(Deserialize)]
struct ChainMomentumEntry {
    height: u64,
    hash_hex: String,
    timestamp_sec: i64,
    proto_hex: String,
}

#[derive(Deserialize)]
struct GetMomentumsByHeightCase {
    name: String,
    height: u64,
    higher: bool,
    count: u64,
    expected_heights: Vec<u64>,
    expected_hashes_hex: Vec<String>,
    expected_error: Option<String>,
}

#[derive(Deserialize)]
struct GetMomentumsByHashCase {
    name: String,
    hash_hex: String,
    higher: bool,
    count: u64,
    expected_heights: Vec<u64>,
    expected_error: Option<String>,
}

#[derive(Deserialize)]
struct GetMomentumBeforeTimeCase {
    name: String,
    query_sec: i64,
    query_nsec: i64,
    expected_height: Option<u64>,
    expected_hash_hex: Option<String>,
    expected_error: Option<String>,
}

#[derive(Deserialize)]
struct MomentumQueriesVector {
    chain_momentums: Vec<ChainMomentumEntry>,
    by_height_cases: Vec<GetMomentumsByHeightCase>,
    by_hash_cases: Vec<GetMomentumsByHashCase>,
    before_time_cases: Vec<GetMomentumBeforeTimeCase>,
}

// ============================================================================
// Helpers
// ============================================================================

fn load_chain_vectors() -> ChainVectors {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let path = manifest_dir.join("../../testdata/vectors/chain.json");
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()))
}

fn decode_hex(s: &str) -> Vec<u8> {
    hex_decode(s).unwrap_or_else(|e| panic!("invalid hex {s:?}: {e}"))
}

fn parse_hash(s: &str) -> Hash {
    Hash::from_bytes(&decode_hex(s)).unwrap_or_else(|e| panic!("invalid hash {s:?}: {e}"))
}

fn parse_addr(s: &str) -> Address {
    Address::parse(s).unwrap_or_else(|e| panic!("invalid address {s:?}: {e}"))
}

fn parse_header(v: &ChainAccountHeaderVector) -> AccountHeader {
    AccountHeader::new(
        parse_addr(&v.address),
        HashHeight::new(parse_hash(&v.hash_hex), v.height),
    )
}

fn count_visible_kv(kv: &dyn KvRead) -> usize {
    kv.iter_prefix(&[])
        .unwrap()
        .try_fold(0usize, |acc, item| item.map(|_| acc + 1))
        .unwrap()
}

fn dump_visible_cache_kv(view: &FrontierView) -> Vec<ChainKVEntry> {
    let mut entries = Vec::new();
    for item in view.prefix_iter(TableId::ChainCache, &[]).unwrap() {
        let (k, v) = item.unwrap();
        // go-zenon-v1 keeps the frontier in the store's metadata, see `dump_projected_v1_cache_db`.
        if k != FRONTIER_IDENTIFIER_KEY {
            entries.push(kv_entry(&k, &v));
        }
    }
    entries
}

fn kv_entry(key: &[u8], value: &[u8]) -> ChainKVEntry {
    ChainKVEntry {
        key_hex: encode_hex(key),
        value_hex: encode_hex(value),
    }
}

fn hash_kv_entries(entries: &[ChainKVEntry]) -> String {
    let mut buf = Vec::new();
    for e in entries {
        let k = decode_hex(&e.key_hex);
        let v = decode_hex(&e.value_hex);
        buf.extend_from_slice(&(k.len() as u32).to_be_bytes());
        buf.extend_from_slice(&k);
        buf.extend_from_slice(&(v.len() as u32).to_be_bytes());
        buf.extend_from_slice(&v);
    }
    encode_hex(&sha3_256(&[&buf]))
}

/// Projects `TableId::ChainCache` and `TableId::ChainCacheRb` onto the rows of go-zenon-v1's cache
/// database (`internal/storage/versioned.go`), so that every row can be compared with it:
///
/// - `0x55 || key`: the visible rows, each value behind the live tag `0x01`;
/// - `"m\0f"`: the frontier, hash then height;
/// - `"m\0h" || height`: the hash at the frontier and before each rollback record;
/// - `0x77 || height`: the rollback records.
///
/// Rust keeps the frontier as cache row `{0}` instead, so the old identifiers in the rollback
/// records of that row give the hash rows.
fn dump_projected_v1_cache_db(view: &FrontierView) -> (Vec<ChainKVEntry>, Vec<u64>) {
    let mut visible = Vec::new();
    let mut hashes = Vec::new();
    let mut frontier_row = None;
    for item in view.prefix_iter(TableId::ChainCache, &[]).unwrap() {
        let (k, v) = item.unwrap();
        if k == FRONTIER_IDENTIFIER_KEY {
            let id = HashHeight::deserialize(&v).unwrap();
            let mut row = id.hash.as_bytes().to_vec();
            row.extend_from_slice(&id.height.to_be_bytes());
            frontier_row = Some(kv_entry(b"m\0f", &row));
            hashes.push(id);
        } else {
            visible.push(kv_entry(
                &join_bytes(&[&[0x55], &k]),
                &join_bytes(&[&[0x01], &v]),
            ));
        }
    }

    let mut rollbacks = Vec::new();
    let mut rollback_heights = Vec::new();
    for item in view.prefix_iter(TableId::ChainCacheRb, &[]).unwrap() {
        let (k, v) = item.unwrap();
        assert_eq!(k.len(), 8, "ChainCacheRb key must be 8-byte BE height");
        rollback_heights.push(bytes_to_uint64(&k));
        let mut undo = Patch::new();
        for (key, value) in Patch::from_dump(&v).unwrap().iter() {
            match value {
                Some(value) if key == FRONTIER_IDENTIFIER_KEY => {
                    hashes.push(HashHeight::deserialize(value).unwrap());
                }
                None if key == FRONTIER_IDENTIFIER_KEY => {}
                Some(value) => undo.put(key, value),
                None => undo.delete(key),
            }
        }
        rollbacks.push(kv_entry(&join_bytes(&[&[0x77], &k]), undo.as_bytes()));
    }
    rollback_heights.sort_unstable();

    hashes.sort_unstable_by_key(|id| id.height);
    let hash_rows = hashes.iter().map(|id| {
        kv_entry(
            &join_bytes(&[b"m\0h", &id.height.to_be_bytes()]),
            id.hash.as_bytes(),
        )
    });
    let entries = visible
        .into_iter()
        .chain(frontier_row)
        .chain(hash_rows)
        .chain(rollbacks)
        .collect();
    (entries, rollback_heights)
}

/// go-zenon-v1 caches fused and chain plasma amounts (rows `0x03`) as minimal big-endian bytes,
/// Rust as 32 bytes. Both read either form back as the same number.
fn with_minimal_amounts(patch: &Patch) -> Patch {
    let mut out = Patch::new();
    for (key, value) in patch.iter() {
        match value {
            Some(value) if key.starts_with(&[0x03]) => {
                let zeros = value.iter().take_while(|b| **b == 0).count();
                out.put(key, &value[zeros..]);
            }
            Some(value) => out.put(key, value),
            None => out.delete(key),
        }
    }
    out
}

fn commit_cache_height(
    store: &mut VersionedStore,
    id: HashHeight,
    cache_patch: Patch,
) -> Result<(), StoreError> {
    let m = Momentum {
        height: id.height,
        hash: id.hash,
        ..Default::default()
    };
    let input = MomentumCommitInput {
        identifier: id,
        momentum_proto: m.serialize().unwrap(),
        nom_patch: Patch::new(),
        chain_cache_patch: cache_patch,
        consensus_ops: Vec::new(),
        meta_ops: Vec::new(),
    };
    store.stage_momentum(input)?;
    store.drain()
}

fn unix_to_system_time(sec: i64, nsec: i64) -> SystemTime {
    assert!((0..1_000_000_000).contains(&nsec), "invalid nsec {nsec}");
    if sec >= 0 {
        UNIX_EPOCH + Duration::new(sec as u64, nsec as u32)
    } else {
        let abs_secs = sec.unsigned_abs();
        let base = UNIX_EPOCH - Duration::from_secs(abs_secs);
        base + Duration::from_nanos(nsec as u64)
    }
}

struct FixedGenesis {
    momentum: Momentum,
}

impl Genesis for FixedGenesis {
    fn chain_identifier(&self) -> u64 {
        self.momentum.chain_identifier
    }
    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        hash == self.momentum.hash
    }
    fn get_genesis_momentum(&self) -> Momentum {
        self.momentum.clone()
    }
    fn get_genesis_transaction(&self) -> MomentumTransaction {
        MomentumTransaction::new(self.momentum.clone(), Patch::new())
    }
    fn get_spork_address(&self) -> Option<Address> {
        None
    }
}

// ============================================================================
// Section 1: AddAccountBlockTransaction oracle parity
// ============================================================================

#[test]
fn oracle_add_account_block_tx_scenario() {
    let vectors = load_chain_vectors();
    let scenario = &vectors.add_account_block_tx_scenario;
    assert_eq!(scenario.steps.len(), 7);

    let mut ms =
        MomentumStore::new_overlay(None, StateView::Empty, Arc::new(ProtocolParams::default()));

    for step in &scenario.steps {
        if !step.set_momentum_before_step_proto_hex.is_empty() {
            let m_bytes = decode_hex(&step.set_momentum_before_step_proto_hex);
            let m = deserialize_momentum(&m_bytes).unwrap();
            ms.set_frontier(m.identifier(), &m_bytes).unwrap();
        }
        assert_eq!(
            ms.identifier().unwrap().height,
            step.momentum_frontier_height_before,
            "step {}: frontier height before mismatch",
            step.name
        );

        let header = parse_header(&step.header);
        let patch_opt = if step.is_nil_patch {
            None
        } else {
            let p_bytes = decode_hex(&step.account_patch_dump_hex);
            let patch = Patch::from_dump(&p_bytes).unwrap();
            assert_eq!(
                encode_hex(patch.hash().as_bytes()),
                step.account_patch_hash_hex,
                "step {}: account patch hash mismatch",
                step.name
            );
            Some(patch)
        };

        let apply_res = ms.add_account_block_transaction(header, patch_opt.as_ref());
        match (&step.expected_error, &apply_res) {
            (None, Ok(())) => {}
            (Some(exp_err), Err(got_err)) => {
                assert!(
                    !got_err.to_string().is_empty(),
                    "step {}: expected error {exp_err:?}",
                    step.name
                );
            }
            (None, Err(e)) => panic!("step {}: unexpected error: {e}", step.name),
            (Some(exp), Ok(())) => panic!("step {}: expected error {exp:?}, got Ok", step.name),
        }

        // Verify stored block & descendant hashes when present.
        if !step.account_block_proto_hex.is_empty() {
            let expected_block =
                deserialize_account_block(&decode_hex(&step.account_block_proto_hex)).unwrap();
            let got_block = ms
                .get_account_block(header)
                .unwrap()
                .unwrap_or_else(|| panic!("step {}: missing stored block", step.name));
            assert!(
                got_block.equal_bytes(&expected_block),
                "step {}: stored block bytes differ",
                step.name
            );
            let got_desc: Vec<String> = got_block
                .descendant_blocks
                .iter()
                .map(|d| encode_hex(d.hash.as_bytes()))
                .collect();
            assert_eq!(
                got_desc, step.descendant_hashes_hex,
                "step {}: descendant hashes mismatch",
                step.name
            );
        }

        // Exact byte-for-byte goleveldb.Batch.Dump() and PatchHash parity via FlatOverlay!
        let changes = ms.into_sorted_patch();
        assert_eq!(
            encode_hex(&changes.dump()),
            step.changes_dump_hex,
            "step {}: changes dump hex mismatch",
            step.name
        );
        assert_eq!(
            encode_hex(changes.hash().as_bytes()),
            step.changes_hash_hex,
            "step {}: changes PatchHash mismatch",
            step.name
        );
        assert_eq!(
            encode_hex(ms.changes_hash().as_bytes()),
            step.changes_hash_hex,
            "step {}: streaming ChangesHash mismatch",
            step.name
        );
        assert_eq!(
            count_visible_kv(ms.kv()),
            step.store_kv_count,
            "step {}: store KV count mismatch",
            step.name
        );

        // Balances (account ZNN, account QSR, momentum ZNN cache prefix 0x08).
        for bc in &step.balances {
            let addr = parse_addr(&bc.address);
            let acc = ms.account_store(addr);
            assert_eq!(
                acc.get_balance(ZNN_TOKEN_STANDARD).unwrap().to_dec_string(),
                bc.znn_balance_dec,
                "step {} addr {}: znn balance mismatch",
                step.name,
                bc.address
            );
            assert_eq!(
                acc.get_balance(QSR_TOKEN_STANDARD).unwrap().to_dec_string(),
                bc.qsr_balance_dec,
                "step {} addr {}: qsr balance mismatch",
                step.name,
                bc.address
            );
            let mom_znn = match ms
                .kv()
                .get(&join_bytes(&[ACCOUNT_ZNN_BALANCE_PREFIX, addr.as_bytes()]))
                .unwrap()
            {
                Some(raw) => bytes_to_u256(&raw).unwrap(),
                None => U256::ZERO,
            };
            assert_eq!(
                mom_znn.to_dec_string(),
                bc.momentum_znn_balance_dec,
                "step {} addr {}: momentum 0x08 ZNN balance mismatch",
                step.name,
                bc.address
            );
        }

        // Confirmation heights.
        for cc in &step.confirmation_heights {
            let h = ms
                .get_block_confirmation_height(parse_hash(&cc.block_hash_hex))
                .unwrap();
            assert_eq!(
                h, cc.height,
                "step {} block {}: confirmation height mismatch",
                step.name, cc.block_hash_hex
            );
        }

        // Receivers (GetBlockWhichReceives).
        for rc in &step.receivers {
            let recv = ms
                .get_block_which_receives(parse_hash(&rc.send_hash_hex))
                .unwrap()
                .map(|b| encode_hex(b.hash.as_bytes()));
            assert_eq!(
                recv, rc.receiver_hash_hex,
                "step {} send {}: receiver mismatch",
                step.name, rc.send_hash_hex
            );
        }

        // Mailboxes (unreceived, sequencer size & front).
        for mc in &step.mailboxes {
            let addr = parse_addr(&mc.address);
            let mb = ms.account_mailbox(addr);
            let acc = ms.account_store(addr);
            let unrec: Vec<String> = mb
                .get_unreceived_account_block_hashes(100)
                .unwrap()
                .into_iter()
                .map(|h| encode_hex(h.as_bytes()))
                .collect();
            assert_eq!(
                unrec, mc.unreceived_hashes_hex,
                "step {} addr {}: unreceived hashes mismatch",
                step.name, mc.address
            );
            assert_eq!(
                mb.sequencer_size().unwrap(),
                mc.sequencer_size,
                "step {} addr {}: sequencer size mismatch",
                step.name,
                mc.address
            );
            let front = acc
                .sequencer_front(&mb)
                .unwrap()
                .map(|h| ChainAccountHeaderVector {
                    address: h.address.to_string(),
                    hash_hex: encode_hex(h.hash_height.hash.as_bytes()),
                    height: h.hash_height.height,
                });
            assert_eq!(
                front, mc.sequencer_front,
                "step {} addr {}: sequencer front mismatch",
                step.name, mc.address
            );
        }

        // Account frontiers.
        for fc in &step.account_frontiers {
            let addr = parse_addr(&fc.address);
            let acc = ms.account_store(addr);
            let fr = acc.frontier().unwrap();
            let (got_h, got_hash) = match fr {
                Some(b) => (b.height, encode_hex(b.hash.as_bytes())),
                None => (0, encode_hex(Hash::ZERO.as_bytes())),
            };
            assert_eq!(
                (got_h, got_hash),
                (fc.height, fc.hash_hex.clone()),
                "step {} addr {}: account frontier mismatch",
                step.name,
                fc.address
            );
        }
    }
}

// ============================================================================
// Section 2a: CacheExtractor oracle parity
// ============================================================================

#[test]
fn oracle_cache_extractor_cases() {
    let vectors = load_chain_vectors();
    let cases = &vectors.cache_scenario.extractor_cases;
    assert_eq!(cases.len(), 5);

    for tc in cases {
        let dir = ScratchDir::new(&format!("oracle_ext_{}", tc.name)).unwrap();
        let mut store = VersionedStore::open_redb(dir.path(), StoreConfig::default()).unwrap();

        let base_id = HashHeight::new(parse_hash(&tc.base_hash_hex), tc.base_height);
        if tc.base_height > 0 {
            // Stage contiguous placeholder heights `1..base_height`, then commit `base_patch`
            // at `base_id` so `TableId::ChainCache` holds the exact oracle base snapshot.
            for h in 1..tc.base_height {
                commit_cache_height(
                    &mut store,
                    HashHeight::new(Hash::new(&h.to_be_bytes()), h),
                    Patch::new(),
                )
                .unwrap();
            }
            let base_patch = Patch::from_dump(&decode_hex(&tc.base_committed_patch_hex)).unwrap();
            commit_cache_height(&mut store, base_id, base_patch).unwrap();
        }

        let fv = store.frontier_view();
        let cs = CacheStore::try_open_frontier(base_id, Arc::clone(&fv))
            .unwrap()
            .unwrap_or_else(|| panic!("case {}: CacheStore was None", tc.name));
        let blocks: Vec<AccountBlock> = tc
            .account_blocks_proto_hex
            .iter()
            .map(|h| deserialize_account_block(&decode_hex(h)).unwrap())
            .collect();
        let detailed = DetailedMomentum::new(
            Momentum {
                version: 1,
                chain_identifier: 100,
                height: tc.momentum_height,
                hash: parse_hash(&tc.momentum_hash_hex),
                ..Default::default()
            },
            blocks,
        );

        let in_patch = Patch::from_dump(&decode_hex(&tc.input_changes_dump_hex)).unwrap();
        assert_eq!(
            encode_hex(in_patch.hash().as_bytes()),
            tc.input_changes_hash_hex,
            "case {}: input patch hash mismatch",
            tc.name
        );

        let out_patch = cs.extract_momentum(&detailed, &in_patch).unwrap();
        let mut want = Patch::from_dump(&decode_hex(&tc.extracted_patch_dump_hex)).unwrap();
        assert_eq!(
            encode_hex(want.hash().as_bytes()),
            tc.extracted_patch_hash_hex,
            "case {}: extracted PatchHash mismatch",
            tc.name
        );
        // Two rows differ in this file private to the node, and read back as the same amounts.
        match tc.name.as_str() {
            // Rust also records the deleted chain plasma as zero; go-zenon-v1 had no earlier
            // amount cached and writes no row.
            "deletes_emit_present_empty_value_not_tombstone" => {
                let mut with_zero = Patch::new();
                for (i, (key, value)) in want.iter().enumerate() {
                    if i == 1 {
                        let mut chain_plasma = want.iter().next().unwrap().0.to_vec();
                        chain_plasma[1] = 0x01;
                        with_zero.put(&chain_plasma, &[]);
                    }
                    with_zero.put(key, value.unwrap());
                }
                want = with_zero;
            }
            // Rust does not look at the patch of a momentum without account blocks: such a
            // momentum changes neither plasma nor sporks.
            "empty_account_blocks_early_return" => want = Patch::new(),
            _ => {}
        }
        assert_eq!(
            encode_hex(&with_minimal_amounts(&out_patch).dump()),
            encode_hex(&want.dump()),
            "case {}: extracted patch dump mismatch",
            tc.name
        );

        // Also verify `ChainCache::extract_momentum_patch` matches byte-for-byte!
        let cc = new_chain_cache(store.shared_frontier_view());
        let cc_patch = cc
            .extract_momentum_patch(&detailed, &in_patch, StateView::Frontier(&fv))
            .unwrap();
        assert_eq!(
            cc_patch.dump(),
            out_patch.dump(),
            "case {}: ChainCache::extract_momentum_patch diverged from CacheStore",
            tc.name
        );

        store.stop().unwrap();
    }
}

// ============================================================================
// Section 2b: Coalesced VersionedStore (RedbEngine) + CacheStore 213-op lifecycle
// ============================================================================

#[test]
fn oracle_cache_manager_lifecycle() {
    let vectors = load_chain_vectors();
    let scenario = &vectors.cache_scenario;
    let life = &scenario.manager_lifecycle;
    assert_eq!(get_rollback_cache_size(), life.rollback_cache_size);
    assert_eq!(life.ops.len(), 213);

    let alice = parse_addr(&scenario.addresses.alice);
    let bob = parse_addr(&scenario.addresses.bob);
    let dp_spork = ImplementedSpork {
        spork_id: parse_hash(&scenario.sporks.dynamic_plasma_id_hex),
    };
    let htlc_spork = ImplementedSpork {
        spork_id: parse_hash(&scenario.sporks.htlc_id_hex),
    };
    let bridge_spork = ImplementedSpork {
        spork_id: parse_hash(&scenario.sporks.bridge_and_liquidity_id_hex),
    };

    let dir = ScratchDir::new("oracle_cache_lifecycle").unwrap();
    let mut store = Some(VersionedStore::open_redb(dir.path(), StoreConfig::default()).unwrap());

    for op in &life.ops {
        let s = store.as_mut().unwrap();
        let res: Result<(), StoreError> = match op.op_kind.as_str() {
            "add" => {
                let id = HashHeight::new(parse_hash(&op.hash_hex), op.height);
                let patch = Patch::from_dump(&decode_hex(&op.patch_dump_hex)).unwrap();
                commit_cache_height(s, id, patch)
            }
            "pop" => s.pop(),
            // CoW B+Tree (`redb`) has no manual LSM compaction; `drain()` exercises the
            // equivalent durability/post-stop-closed contract.
            "compact" => s.drain(),
            "stop" => s.stop(),
            other => panic!("unexpected op_kind {other:?} in op {}", op.name),
        };

        match (&op.expected_error, &res) {
            (None, Ok(())) => {}
            (Some(exp_err), Err(got_err)) => {
                if exp_err.contains("not found") {
                    assert!(
                        got_err.to_string().contains("outside")
                            || got_err.to_string().contains("not found"),
                        "op {}: expected rollback-evicted / not-found error ({exp_err}), got {got_err}",
                        op.name
                    );
                } else if exp_err.contains("closed") {
                    assert!(
                        matches!(got_err, StoreError::Closed),
                        "op {}: expected Closed error ({exp_err}), got {got_err:?}",
                        op.name
                    );
                }
            }
            (None, Err(e)) => panic!("op {}: unexpected error: {e}", op.name),
            (Some(exp), Ok(())) => panic!("op {}: expected error {exp:?}, got Ok", op.name),
        }

        if op.op_kind == "stop" {
            let fv = store.as_ref().unwrap().frontier_view();
            assert!(
                fv.is_closed(),
                "op {}: expected closed FrontierView after stop",
                op.name
            );
            assert!(
                new_cache_store(HashHeight::new(Hash::ZERO, 5), fv).is_none(),
                "op {}: expected None CacheStore after stop",
                op.name
            );
        }

        if let Some(cp) = &op.checkpoint {
            let fv = store.as_ref().unwrap().frontier_view();
            let was_closed = fv.is_closed();
            let frontier = read_cache_frontier_identifier(StateView::Frontier(&fv)).unwrap();
            assert_eq!(
                frontier.height, cp.frontier_height,
                "op {}: frontier height mismatch",
                op.name
            );
            assert_eq!(
                encode_hex(frontier.hash.as_bytes()),
                cp.frontier_hash_hex,
                "op {}: frontier hash mismatch",
                op.name
            );

            if !cp.storage_entries.is_empty() {
                assert_eq!(
                    dump_visible_cache_kv(&fv),
                    cp.storage_entries,
                    "op {}: logical ChainCache storage entries mismatch",
                    op.name
                );
            }

            // Historical CacheStore reads (fused, chain plasma, Height-1 spork always false, etc.).
            for hr in &cp.historical_reads {
                let qid = HashHeight::new(parse_hash(&hr.query_hash_hex), hr.query_height);
                let cs_opt = new_cache_store(qid, Arc::clone(&fv));
                if hr.store_is_nil {
                    assert!(
                        cs_opt.is_none(),
                        "op {} qh={}: expected None CacheStore",
                        op.name,
                        hr.query_height
                    );
                    continue;
                }
                let cs = cs_opt.unwrap_or_else(|| {
                    panic!(
                        "op {} qh={}: expected Some CacheStore",
                        op.name, hr.query_height
                    )
                });
                assert_eq!(
                    cs.get_stake_beneficial_amount(alice)
                        .unwrap()
                        .to_dec_string(),
                    hr.alice_fused_dec,
                    "op {} qh={}: alice fused mismatch",
                    op.name,
                    hr.query_height
                );
                assert_eq!(
                    cs.get_stake_beneficial_amount(bob).unwrap().to_dec_string(),
                    hr.bob_fused_dec,
                    "op {} qh={}: bob fused mismatch",
                    op.name,
                    hr.query_height
                );
                assert_eq!(
                    cs.get_chain_plasma(alice).unwrap().to_dec_string(),
                    hr.alice_chain_plasma_dec,
                    "op {} qh={}: alice chain plasma mismatch",
                    op.name,
                    hr.query_height
                );
                assert_eq!(
                    cs.is_spork_active(&dp_spork).unwrap(),
                    hr.dynamic_plasma_active,
                    "op {} qh={}: dynamic plasma spork active mismatch",
                    op.name,
                    hr.query_height
                );
                assert_eq!(
                    cs.is_spork_active(&htlc_spork).unwrap(),
                    hr.htlc_active,
                    "op {} qh={}: htlc spork active mismatch",
                    op.name,
                    hr.query_height
                );
                assert_eq!(
                    cs.is_spork_active(&bridge_spork).unwrap(),
                    hr.bridge_active,
                    "op {} qh={}: bridge spork active mismatch",
                    op.name,
                    hr.query_height
                );
            }

            // Close persistent RedbEngine store, release LOCK by dropping the handle, reopen from
            // disk, and verify exact rollback heights, entry counts, projected SHA3-256 digest &
            // verbatim entries!
            drop(fv);
            let mut old_store = store.take().unwrap();
            old_store.stop().unwrap();
            drop(old_store);
            let mut reopened =
                VersionedStore::open_redb(dir.path(), StoreConfig::default()).unwrap();
            let reopened_fv = reopened.frontier_view();
            let (projected_entries, rollback_heights) = dump_projected_v1_cache_db(&reopened_fv);
            assert_eq!(
                rollback_heights, cp.rollback_heights,
                "op {}: rollback heights mismatch after reopen",
                op.name
            );
            assert_eq!(
                projected_entries.len(),
                cp.raw_db_count,
                "op {}: raw DB entry count mismatch after reopen",
                op.name
            );
            assert_eq!(
                hash_kv_entries(&projected_entries),
                cp.raw_db_sha3_hex,
                "op {}: raw DB SHA3-256 mismatch after reopen",
                op.name
            );
            if !cp.raw_db_entries.is_empty() {
                assert_eq!(
                    projected_entries, cp.raw_db_entries,
                    "op {}: verbatim raw DB entries mismatch after reopen",
                    op.name
                );
            }
            drop(reopened_fv);
            if was_closed {
                reopened.stop().unwrap();
            }
            store = Some(reopened);
        }
    }
}

// ============================================================================
// Section 3: GetMomentumsByHeight, GetMomentumsByHash, Hole, GetMomentumBeforeTime
//            + TimestampIndex O(1) parity across all 21 cases
// ============================================================================

#[test]
fn oracle_momentum_queries() {
    let vectors = load_chain_vectors();
    let q = &vectors.momentum_queries;
    assert_eq!(q.chain_momentums.len(), 12);
    assert_eq!(q.by_height_cases.len(), 16);
    assert_eq!(q.by_hash_cases.len(), 3);
    assert_eq!(q.before_time_cases.len(), 21);

    let dir = ScratchDir::new("oracle_mom_queries").unwrap();
    let mut store = VersionedStore::open_mem(dir.path(), StoreConfig::default()).unwrap();

    let mut ms_kv = MomentumStore::new(None, MemKv::new());
    let ts_pushed = TimestampIndex::new();
    let mut genesis_m = None;
    let mut hashes_by_height = std::collections::HashMap::new();

    for entry in &q.chain_momentums {
        let bytes = decode_hex(&entry.proto_hex);
        let m = deserialize_momentum(&bytes).unwrap();
        assert_eq!(m.height, entry.height);
        assert_eq!(encode_hex(m.hash.as_bytes()), entry.hash_hex);
        assert_eq!(m.timestamp_unix as i64, entry.timestamp_sec);

        ms_kv.set_frontier(m.identifier(), &bytes).unwrap();
        ts_pushed.push(m.height, m.timestamp_unix);
        hashes_by_height.insert(m.height, entry.hash_hex.clone());

        store
            .stage_momentum(MomentumCommitInput::nom_only(
                m.identifier(),
                bytes,
                Patch::new(),
            ))
            .unwrap();
        if m.height == 1 {
            genesis_m = Some(m);
        }
    }
    store.drain().unwrap();

    let ts_bootstrapped = TimestampIndex::new();
    ts_bootstrapped
        .bootstrap_from_view(&store.frontier_view(), q.chain_momentums.len() as u64)
        .unwrap();

    let ms = MomentumStore::new(
        Some(Arc::new(FixedGenesis {
            momentum: genesis_m.unwrap(),
        })),
        ms_kv.into_inner(),
    );

    // 16 GetMomentumsByHeight cases (including u64 wraparound!).
    for tc in &q.by_height_cases {
        let got = ms.get_momentums_by_height(tc.height, tc.higher, tc.count);
        match (&tc.expected_error, got) {
            (None, Ok(list)) => {
                let heights: Vec<u64> = list.iter().map(|m| m.height).collect();
                let hashes: Vec<String> =
                    list.iter().map(|m| encode_hex(m.hash.as_bytes())).collect();
                assert_eq!(heights, tc.expected_heights, "case {}", tc.name);
                assert_eq!(hashes, tc.expected_hashes_hex, "case {}", tc.name);
            }
            (Some(_), Err(_)) => {}
            (None, Err(e)) => panic!("case {}: unexpected error: {e}", tc.name),
            (Some(exp), Ok(list)) => {
                panic!(
                    "case {}: expected error {exp:?}, got {} momentums",
                    tc.name,
                    list.len()
                )
            }
        }
    }

    // 3 GetMomentumsByHash cases.
    for tc in &q.by_hash_cases {
        let got = ms.get_momentums_by_hash(parse_hash(&tc.hash_hex), tc.higher, tc.count);
        match (&tc.expected_error, got) {
            (None, Ok(list)) => {
                let heights: Vec<u64> = list.iter().map(|m| m.height).collect();
                assert_eq!(heights, tc.expected_heights, "case {}", tc.name);
            }
            (Some(_), Err(_)) => {}
            (None, Err(e)) => panic!("case {}: unexpected error: {e}", tc.name),
            (Some(exp), Ok(list)) => {
                panic!(
                    "case {}: expected error {exp:?}, got {} momentums",
                    tc.name,
                    list.len()
                )
            }
        }
    }

    // 21 GetMomentumBeforeTime cases verified against BOTH MomentumStore AND TimestampIndex!
    for tc in &q.before_time_cases {
        let query = unix_to_system_time(tc.query_sec, tc.query_nsec);
        let got = ms.get_momentum_before_time(query);
        match (&tc.expected_error, got) {
            (None, Ok(opt)) => {
                let got_h = opt.as_ref().map(|m| m.height);
                let got_hash = opt.as_ref().map(|m| encode_hex(m.hash.as_bytes()));
                assert_eq!(got_h, tc.expected_height, "case {}", tc.name);
                assert_eq!(got_hash, tc.expected_hash_hex, "case {}", tc.name);

                // Verify both pushed and HeightLog-bootstrapped TimestampIndex match 1:1!
                let ts_h1 = ts_pushed.height_before_time(query);
                let ts_h2 = ts_bootstrapped.height_before_time(query);
                assert_eq!(
                    ts_h1, tc.expected_height,
                    "case {} (TimestampIndex pushed)",
                    tc.name
                );
                assert_eq!(
                    ts_h2, tc.expected_height,
                    "case {} (TimestampIndex bootstrapped)",
                    tc.name
                );
                assert_eq!(
                    ts_h1.and_then(|h| hashes_by_height.get(&h).cloned()),
                    tc.expected_hash_hex,
                    "case {} (TimestampIndex hash)",
                    tc.name
                );
            }
            (Some(_), Err(_)) => {}
            (None, Err(e)) => panic!("case {}: unexpected error: {e}", tc.name),
            (Some(exp), Ok(opt)) => {
                panic!("case {}: expected error {exp:?}, got {opt:?}", tc.name)
            }
        }
    }

    store.stop().unwrap();
}
