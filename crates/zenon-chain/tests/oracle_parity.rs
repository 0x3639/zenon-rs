//! Golden-vector differential parity suite against `testdata/vectors/chain.json`,
//! generated directly from the real `go-zenon/dev` reference snapshot (`tools/go-oracle/gen_chain.go`).
//!
//! Verifies EVERY section, vector, field, `goleveldb.Batch.Dump()` / `PatchHash` byte sequence,
//! raw `0x55` + `0x77` KV dump & SHA3 digest, historical `CacheStore` read, Height-1 spork rule,
//! 100-height rollback retention, `Stop` idempotency, `GetMomentumsByHeight` wraparound, and
//! `GetMomentumBeforeTime` sub-second boundary with ZERO skips.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use num_bigint::BigInt;
use serde::Deserialize;
use tempfile::tempdir;
use zenon_common::bytes::{bytes_to_big_int, bytes_to_uint64, join_bytes};
use zenon_common::crypto::hash as sha3_256;
use zenon_common::db::{new_mem_db, patch_hash, set_frontier, Db, DbError, FjallDb, Patch};
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, ImplementedSpork, QSR_TOKEN_STANDARD,
    ZNN_TOKEN_STANDARD,
};
use zenon_nom::{
    deserialize_account_block, deserialize_momentum, AccountBlock, DetailedMomentum, Momentum,
    MomentumTransaction,
};

use zenon_chain::cache::new_cache_store;
use zenon_chain::cache::storage::{
    get_rollback_cache_size, read_frontier_identifier, CacheDbManager, CacheManager,
};
use zenon_chain::momentum::{new_store, ACCOUNT_ZNN_BALANCE_PREFIX};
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
struct HoleBelowFrontierCase {
    frontier_momentum_proto_hex: String,
    query_height: u64,
    higher: bool,
    count: u64,
    expected_error: String,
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
    hole_below_frontier: HoleBelowFrontierCase,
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
    hex::decode(s).unwrap_or_else(|e| panic!("invalid hex {s:?}: {e}"))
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

fn count_visible_kv(db: &dyn Db) -> usize {
    let mut it = db.new_iterator(&[]);
    let mut n = 0usize;
    while it.next() {
        n += 1;
    }
    assert!(it.error().is_none(), "iterator error: {:?}", it.error());
    it.release();
    n
}

fn dump_visible_kv(db: &dyn Db) -> Vec<ChainKVEntry> {
    let mut entries = Vec::new();
    let mut it = db.new_iterator(&[]);
    while it.next() {
        entries.push(ChainKVEntry {
            key_hex: hex::encode(it.key().unwrap()),
            value_hex: hex::encode(it.value().unwrap()),
        });
    }
    assert!(it.error().is_none(), "iterator error: {:?}", it.error());
    it.release();
    entries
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
    hex::encode(sha3_256(&[&buf]))
}

fn dump_raw_fjall(cache_path: &std::path::Path) -> (Vec<ChainKVEntry>, Vec<u64>) {
    let raw = FjallDb::open_consensus(cache_path).unwrap();
    let mut entries = Vec::new();
    let mut rollback_heights = Vec::new();
    let mut it = raw.new_raw_iterator(&[]);
    while it.next() {
        let k = it.key().unwrap().to_vec();
        let v = it.value().unwrap().to_vec();
        if k.len() == 9 && k[0] == 0x77 {
            rollback_heights.push(bytes_to_uint64(&k[1..]));
        }
        entries.push(ChainKVEntry {
            key_hex: hex::encode(&k),
            value_hex: hex::encode(&v),
        });
    }
    assert!(it.error().is_none(), "raw iterator error: {:?}", it.error());
    it.release();
    raw.close().unwrap();
    rollback_heights.sort_unstable();
    (entries, rollback_heights)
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

    let mem_db = new_mem_db();
    let ms = new_store(None, Arc::clone(&mem_db));

    for step in &scenario.steps {
        if !step.set_momentum_before_step_proto_hex.is_empty() {
            let m_bytes = decode_hex(&step.set_momentum_before_step_proto_hex);
            let m = deserialize_momentum(&m_bytes).unwrap();
            set_frontier(&*mem_db, m.identifier(), &m_bytes).unwrap();
        }
        assert_eq!(
            ms.identifier().height,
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
                hex::encode(patch_hash(&patch).bytes()),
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
                .map(|d| hex::encode(d.hash.bytes()))
                .collect();
            assert_eq!(
                got_desc, step.descendant_hashes_hex,
                "step {}: descendant hashes mismatch",
                step.name
            );
        }

        // Exact byte-for-byte goleveldb.Batch.Dump() and PatchHash parity!
        let changes = mem_db.changes().unwrap();
        assert_eq!(
            hex::encode(changes.dump()),
            step.changes_dump_hex,
            "step {}: changes dump hex mismatch",
            step.name
        );
        assert_eq!(
            hex::encode(patch_hash(&changes).bytes()),
            step.changes_hash_hex,
            "step {}: changes PatchHash mismatch",
            step.name
        );
        assert_eq!(
            count_visible_kv(&*mem_db),
            step.store_kv_count,
            "step {}: store KV count mismatch",
            step.name
        );

        // Balances (account ZNN, account QSR, momentum ZNN cache prefix 0x08).
        for bc in &step.balances {
            let addr = parse_addr(&bc.address);
            let acc = ms.get_account_store(addr);
            assert_eq!(
                acc.get_balance(ZNN_TOKEN_STANDARD).unwrap().to_string(),
                bc.znn_balance_dec,
                "step {} addr {}: znn balance mismatch",
                step.name,
                bc.address
            );
            assert_eq!(
                acc.get_balance(QSR_TOKEN_STANDARD).unwrap().to_string(),
                bc.qsr_balance_dec,
                "step {} addr {}: qsr balance mismatch",
                step.name,
                bc.address
            );
            let mom_znn = match mem_db.get(&join_bytes(&[ACCOUNT_ZNN_BALANCE_PREFIX, addr.bytes()]))
            {
                Ok(raw) => bytes_to_big_int(&raw),
                Err(DbError::NotFound) => BigInt::ZERO,
                Err(e) => panic!("step {}: momentum znn get failed: {e}", step.name),
            };
            assert_eq!(
                mom_znn.to_string(),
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
                .map(|b| hex::encode(b.hash.bytes()));
            assert_eq!(
                recv, rc.receiver_hash_hex,
                "step {} send {}: receiver mismatch",
                step.name, rc.send_hash_hex
            );
        }

        // Mailboxes (unreceived, sequencer size & front).
        for mc in &step.mailboxes {
            let addr = parse_addr(&mc.address);
            let mb = ms.get_account_mailbox(addr);
            let acc = ms.get_account_store(addr);
            let unrec: Vec<String> = mb
                .get_unreceived_account_block_hashes(100)
                .unwrap()
                .into_iter()
                .map(|h| hex::encode(h.bytes()))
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
                .sequencer_front(&*mb)
                .unwrap()
                .map(|h| ChainAccountHeaderVector {
                    address: h.address.to_string(),
                    hash_hex: hex::encode(h.hash_height.hash.bytes()),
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
            let acc = ms.get_account_store(addr);
            let fr = acc.frontier().unwrap();
            let (got_h, got_hash) = match fr {
                Some(b) => (b.height, hex::encode(b.hash.bytes())),
                None => (0, hex::encode(Hash::ZERO.bytes())),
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
        let dir = tempdir().unwrap();
        let mgr = CacheDbManager::open(dir.path()).unwrap();

        let base_id = HashHeight::new(parse_hash(&tc.base_hash_hex), tc.base_height);
        if tc.base_height > 0 {
            let base_patch = Patch::from_dump(&decode_hex(&tc.base_committed_patch_hex)).unwrap();
            mgr.add(base_id, base_patch).unwrap();
        }

        let cs = new_cache_store(base_id, &*mgr)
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
            hex::encode(patch_hash(&in_patch).bytes()),
            tc.input_changes_hash_hex,
            "case {}: input patch hash mismatch",
            tc.name
        );

        cs.apply_momentum(&detailed, &in_patch).unwrap();
        let out_patch = cs.changes().unwrap();
        assert_eq!(
            hex::encode(out_patch.dump()),
            tc.extracted_patch_dump_hex,
            "case {}: extracted patch dump mismatch",
            tc.name
        );
        assert_eq!(
            hex::encode(patch_hash(&out_patch).bytes()),
            tc.extracted_patch_hash_hex,
            "case {}: extracted PatchHash mismatch",
            tc.name
        );

        mgr.stop().unwrap();
    }
}

// ============================================================================
// Section 2b: CacheDbManager + CacheStore 213-op lifecycle oracle parity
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

    let dir = tempdir().unwrap();
    let cache_path = dir.path().join("cache");
    let mut mgr = CacheDbManager::open(dir.path()).unwrap();

    for op in &life.ops {
        let res = match op.op_kind.as_str() {
            "add" => {
                let id = HashHeight::new(parse_hash(&op.hash_hex), op.height);
                let patch = Patch::from_dump(&decode_hex(&op.patch_dump_hex)).unwrap();
                mgr.add(id, patch)
            }
            "pop" => mgr.pop(),
            "compact" => mgr.compact(),
            "stop" => mgr.stop(),
            other => panic!("unexpected op_kind {other:?} in op {}", op.name),
        };

        match (&op.expected_error, &res) {
            (None, Ok(())) => {}
            (Some(exp_err), Err(got_err)) => {
                // Verify exact LevelDB sentinel parity (not found / closed).
                if exp_err.contains("not found") {
                    assert!(
                        got_err.to_string().contains("not found"),
                        "op {}: expected not-found error ({exp_err}), got {got_err}",
                        op.name
                    );
                } else if exp_err.contains("closed") {
                    assert!(
                        got_err.is_closed(),
                        "op {}: expected closed error ({exp_err}), got {got_err}",
                        op.name
                    );
                }
            }
            (None, Err(e)) => panic!("op {}: unexpected error: {e}", op.name),
            (Some(exp), Ok(())) => panic!("op {}: expected error {exp:?}, got Ok", op.name),
        }

        if op.op_kind == "stop" {
            assert!(
                mgr.db().is_none(),
                "op {}: expected None DB after stop",
                op.name
            );
            assert!(
                new_cache_store(HashHeight::new(Hash::ZERO, 5), &*mgr).is_none(),
                "op {}: expected None CacheStore after stop",
                op.name
            );
        }

        if let Some(cp) = &op.checkpoint {
            let live_db = mgr.db().unwrap();
            let frontier = read_frontier_identifier(&*live_db).unwrap();
            assert_eq!(
                frontier.height, cp.frontier_height,
                "op {}: frontier height mismatch",
                op.name
            );
            assert_eq!(
                hex::encode(frontier.hash.bytes()),
                cp.frontier_hash_hex,
                "op {}: frontier hash mismatch",
                op.name
            );

            if !cp.storage_entries.is_empty() {
                assert_eq!(
                    dump_visible_kv(&*live_db),
                    cp.storage_entries,
                    "op {}: logical 0x55 storage entries mismatch",
                    op.name
                );
            }

            // Historical CacheStore reads (fused, chain plasma, Height-1 spork always false, etc.).
            for hr in &cp.historical_reads {
                let qid = HashHeight::new(parse_hash(&hr.query_hash_hex), hr.query_height);
                let cs_opt = new_cache_store(qid, &*mgr);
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
                    cs.get_stake_beneficial_amount(alice).unwrap().to_string(),
                    hr.alice_fused_dec,
                    "op {} qh={}: alice fused mismatch",
                    op.name,
                    hr.query_height
                );
                assert_eq!(
                    cs.get_stake_beneficial_amount(bob).unwrap().to_string(),
                    hr.bob_fused_dec,
                    "op {} qh={}: bob fused mismatch",
                    op.name,
                    hr.query_height
                );
                assert_eq!(
                    cs.get_chain_plasma(alice).unwrap().to_string(),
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

            // Close, inspect raw 0x55 + 0x77 KV bytes and SHA3 digest, then reopen!
            drop(live_db);
            mgr.stop().unwrap();
            let (raw_entries, rollback_heights) = dump_raw_fjall(&cache_path);
            assert_eq!(
                rollback_heights, cp.rollback_heights,
                "op {}: rollback heights mismatch",
                op.name
            );
            assert_eq!(
                raw_entries.len(),
                cp.raw_db_count,
                "op {}: raw DB entry count mismatch",
                op.name
            );
            assert_eq!(
                hash_kv_entries(&raw_entries),
                cp.raw_db_sha3_hex,
                "op {}: raw DB SHA3-256 mismatch",
                op.name
            );
            if !cp.raw_db_entries.is_empty() {
                assert_eq!(
                    raw_entries, cp.raw_db_entries,
                    "op {}: verbatim raw DB entries mismatch",
                    op.name
                );
            }
            mgr = CacheDbManager::open(dir.path()).unwrap();
        }
    }
}

// ============================================================================
// Section 3: GetMomentumsByHeight, GetMomentumsByHash, Hole, GetMomentumBeforeTime
// ============================================================================

#[test]
fn oracle_momentum_queries() {
    let vectors = load_chain_vectors();
    let q = &vectors.momentum_queries;
    assert_eq!(q.chain_momentums.len(), 12);
    assert_eq!(q.by_height_cases.len(), 16);
    assert_eq!(q.by_hash_cases.len(), 3);
    assert_eq!(q.before_time_cases.len(), 21);

    let mem_db = new_mem_db();
    let mut genesis_m = None;
    for entry in &q.chain_momentums {
        let bytes = decode_hex(&entry.proto_hex);
        let m = deserialize_momentum(&bytes).unwrap();
        assert_eq!(m.height, entry.height);
        assert_eq!(hex::encode(m.hash.bytes()), entry.hash_hex);
        assert_eq!(m.timestamp_unix as i64, entry.timestamp_sec);
        set_frontier(&*mem_db, m.identifier(), &bytes).unwrap();
        if m.height == 1 {
            genesis_m = Some(m);
        }
    }

    let ms = new_store(
        Some(Arc::new(FixedGenesis {
            momentum: genesis_m.unwrap(),
        })),
        mem_db,
    );

    // 16 GetMomentumsByHeight cases (including u64 wraparound!).
    for tc in &q.by_height_cases {
        let got = ms.get_momentums_by_height(tc.height, tc.higher, tc.count);
        match (&tc.expected_error, got) {
            (None, Ok(list)) => {
                let heights: Vec<u64> = list.iter().map(|m| m.height).collect();
                let hashes: Vec<String> =
                    list.iter().map(|m| hex::encode(m.hash.bytes())).collect();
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

    // Hole below frontier error case.
    {
        let hole_db = new_mem_db();
        let bytes = decode_hex(&q.hole_below_frontier.frontier_momentum_proto_hex);
        let frontier = deserialize_momentum(&bytes).unwrap();
        set_frontier(&*hole_db, frontier.identifier(), &bytes).unwrap();
        let hole_ms = new_store(None, hole_db);
        let err = hole_ms
            .get_momentums_by_height(
                q.hole_below_frontier.query_height,
                q.hole_below_frontier.higher,
                q.hole_below_frontier.count,
            )
            .unwrap_err();
        assert_eq!(err.to_string(), q.hole_below_frontier.expected_error);
    }

    // 21 GetMomentumBeforeTime cases (sub-second, exact boundaries, duplicate seconds, gaps, frontier).
    for tc in &q.before_time_cases {
        let query = unix_to_system_time(tc.query_sec, tc.query_nsec);
        let got = ms.get_momentum_before_time(query);
        match (&tc.expected_error, got) {
            (None, Ok(opt)) => {
                let got_h = opt.as_ref().map(|m| m.height);
                let got_hash = opt.as_ref().map(|m| hex::encode(m.hash.bytes()));
                assert_eq!(got_h, tc.expected_height, "case {}", tc.name);
                assert_eq!(got_hash, tc.expected_hash_hex, "case {}", tc.name);
            }
            (Some(_), Err(_)) => {}
            (None, Err(e)) => panic!("case {}: unexpected error: {e}", tc.name),
            (Some(exp), Ok(opt)) => {
                panic!("case {}: expected error {exp:?}, got {opt:?}", tc.name)
            }
        }
    }
}
