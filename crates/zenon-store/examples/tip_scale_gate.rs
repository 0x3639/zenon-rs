//! Phase 1 Mandatory Tip-Scale Exit Gate (`B4 + C5`) for `zenon-store`.
//!
//! Benchmarks real [`VersionedStore`] (`RedbEngine` + `HeightLog` + `HotStateCache` +
//! Stage-5 double-buffered flusher) replaying all `20,000` real mainnet `0x66` `Patch.Dump()`
//! records from `test/.scratch/v1-baseline/kv_trace_alphanet.bin` (`100,001..=110,000` early
//! populated era + `14,496,514..=14,506,513` tip era) across:
//! - Key-cardinality scaling ladder (`0`, `1M`, `10M`, full mainnet tip `40.42M` live `NomState` keys)
//! - Stage-5 batch sizes (`256`, `1024`, `4096`, hard-capped at `64 MiB` staged bytes) and `max_age_ms`
//! - `HotStateCache` (`128 MiB` vs `512 MiB`) and `redb_cache_bytes` (`128 MiB` / `256 MiB` / `512 MiB`)
//! - Critical A/B split-index upper-bound test (`full_redb` vs mock `split_hash` vs mock `split_hash+blks`)
//!
//! **Important scientific caveat on A/B modes:**
//! - `full_redb` benchmarks the **real, fully implemented P1a/P1b `VersionedStore` layout**.
//! - `split_hash` and `split_hash+blks` are **mock upper bounds** that divert write-once keys
//!   to an unindexed `fdatasync`'d append log with zero-cost `None` lookups (excluding real
//!   `28.14M`-key index maintenance and point-lookup costs). Commit P1c must re-run this gate
//!   against the real `WriteOnceStore` including a point-lookup workload.
//!
//! **CLI flags:**
//! - `--trace <path>` (default `test/.scratch/v1-baseline/kv_trace_alphanet.bin`)
//! - `--work-dir <path>` (default `test/.scratch/p1b-tip-scale`)
//! - `--scales <csv>` (e.g. `0,1000000,10000000,tip`)
//! - `--modes <csv>` (subset of `full_redb,split_hash,split_hash+blks`; overrides default matrix)
//! - `--batches <csv>` (default `256,1024,4096`)
//! - `--max-age-ms <ms>` (default `3600000` for batch-size isolation; use `250` for locked config)
//! - `--hot-mb <csv>` / `--hot-cache-mib <csv>` (default `128,512`)
//! - `--redb-mb <csv>` / `--redb-cache-mib <csv>` (default `128,512`)
//! - `--repeats <n>` (default `1`; run `n` independent trials per configuration)
//! - `--no-ab-split`, `--no-blocks-split`, `--no-50ms-age`, `--no-cache-sweep`, `--no-iso-hlog`,
//!   `--keep-fixtures`
//!
//! Example (locked production configuration with 3 repeats):
//! ```sh
//! CARGO_TARGET_DIR=test/.scratch/p1b-tip-scale/target \
//!   cargo run --locked --release -p zenon-store --example tip_scale_gate -- \
//!     --scales 0,1000000,10000000,tip --modes full_redb,split_hash+blks \
//!     --batches 1024,4096 --max-age-ms 250 --hot-mb 512 --redb-mb 256 \
//!     --repeats 3 --no-50ms-age --no-cache-sweep --no-iso-hlog
//! ```

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use redb::{Builder, Database, Durability, TableDefinition};
use zenon_common::types::{deserialize_hash_height, Hash, HashHeight};
use zenon_store::{
    FlushPolicy, HeightLog, HeightLogConfig, HotStateCache, KvIter, MomentumCommitInput, Patch,
    RedbEngine, StateBackend, StateSnapshot, StoreConfig, StoreError, TableId, TableWrite,
    VersionedStore, WriteBatch, COMMIT_TX_ID_KEY, DEFAULT_FLUSH_MAX_STAGED_BYTES,
};

const TRACE_MAGIC: &[u8; 8] = b"ZNKV0001";
const EARLY_WINDOW_LEN: usize = 10_000;
const MIB: usize = 1024 * 1024;

// Exact live NomState cardinalities at mainnet h = 14,506,513 (`kv_stats_mainnet.json`,
// excluding `[0x02]` momentum bodies routed to HeightLog and ~97.8% dead EnableDeleteDb tombstones
// in `0x04||0x05`).
const TIP_ACCOUNTS: usize = 22_319;
const TIP_MOM_HEIGHT_BY_HASH: usize = 14_506_513; // 0x01 (33B -> 8B)  write-once random-hash
const TIP_ACCT_HEIGHT_BY_HASH: usize = 3_291_991; // 0x03||0x01 (54B -> 8B)  write-once random-hash
const TIP_ACCT_BLOCK_BY_HEIGHT: usize = 3_291_991; // 0x03||0x02 (30B -> 441B) append-only per-acct
const TIP_ACCT_BALANCE: usize = 31_070; // 0x03||0x03 (32B -> 32B) mutable hot
const TIP_CONTRACT_STORAGE: usize = 7_727_188; // 0x03||0x04 (51B -> 66B) contract storage
const TIP_CHAIN_PLASMA: usize = 11_033; // 0x03||0x05 (22B -> 32B) mutable hot
const TIP_RECV_MARKER: usize = 476_386; // 0x03||0x06 (54B -> 8B)  write-once random-hash
const TIP_MB_PERM_UNRECV: usize = 1_657_138; // 0x04||0x04 (54B -> 8B)  write-once random-hash
const TIP_MB_PENDING_LIVE: usize = 36_380; // 0x04||0x05 (54B -> 8B)  live (~2.2% of 1.66M)
const TIP_MB_BLOCK_RECV: usize = 1_620_755; // 0x04||0x06 (54B -> 66B) write-once random-hash
const TIP_MB_SEQ_HEADER: usize = 1_144_373; // 0x04||0x08 (30B -> 65B) append-only per-contract
const TIP_BLK_CONFIRM_HEIGHT: usize = 3_291_991; // 0x05 (33B -> 8B)  write-once random-hash
const TIP_ACCT_HEADER_BY_HASH: usize = 3_291_991; // 0x09 (33B -> 66B) write-once random-hash

const TIP_TOTAL_LIVE_KEYS: usize = TIP_MOM_HEIGHT_BY_HASH
    + TIP_ACCOUNTS // 0x03||0x00
    + TIP_ACCT_HEIGHT_BY_HASH
    + TIP_ACCT_BLOCK_BY_HEIGHT
    + TIP_ACCT_BALANCE
    + TIP_CONTRACT_STORAGE
    + TIP_CHAIN_PLASMA
    + TIP_RECV_MARKER
    + 11 // 0x03||0x07
    + TIP_MB_PERM_UNRECV
    + TIP_MB_PENDING_LIVE
    + TIP_MB_BLOCK_RECV
    + 11 // 0x04||0x07
    + TIP_MB_SEQ_HEADER
    + TIP_BLK_CONFIRM_HEIGHT
    + TIP_ACCOUNTS // 0x08
    + TIP_ACCT_HEADER_BY_HASH;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SplitMode {
    /// All NomState keys (except `[0x02]` in HeightLog) live in `redb`.
    FullRedb,
    /// Write-once random-hash keys (`0x01`, `0x05`, `0x09`, `0x03||0x01`, `0x03||0x06`,
    /// `0x04||0x04`, `0x04||0x06`) diverted out of `redb` to an `fdatasync`'d sequential append log.
    SplitHash,
    /// Write-once random-hash keys AND `0x03||addr||0x02` account block bodies diverted out of `redb`.
    SplitHashAndBlocks,
}

impl SplitMode {
    const fn label(self) -> &'static str {
        match self {
            Self::FullRedb => "full_redb",
            Self::SplitHash => "split_hash",
            Self::SplitHashAndBlocks => "split_hash+blks",
        }
    }

    #[inline]
    fn is_diverted_key(self, key: &[u8]) -> bool {
        match self {
            Self::FullRedb => false,
            Self::SplitHash => is_write_once_hash_key(key),
            Self::SplitHashAndBlocks => is_write_once_hash_key(key) || is_acct_block_body_key(key),
        }
    }
}

/// Identifies the 7 mainnet write-once random-hash prefixes (`28.14M` keys at tip `h = 14.51M`):
/// `0x01`, `0x05`, `0x09`, `0x03||addr||0x01`, `0x03||addr||0x06`, `0x04||addr||0x04`, `0x04||addr||0x06`.
#[inline]
fn is_write_once_hash_key(key: &[u8]) -> bool {
    match key.first().copied() {
        Some(0x01 | 0x05 | 0x09) => true,
        Some(0x03) if key.len() >= 22 => matches!(key[21], 0x01 | 0x06),
        Some(0x04) if key.len() >= 22 => matches!(key[21], 0x04 | 0x06),
        _ => false,
    }
}

/// Identifies `0x03 || addr[20] || 0x02 || be_u64(h)` append-only account block bodies (`3.29M` keys, `1.45 GiB`).
#[inline]
fn is_acct_block_body_key(key: &[u8]) -> bool {
    key.len() >= 22 && key[0] == 0x03 && key[21] == 0x02
}

/// Identifies hot mutable account keys (`~86.8K` keys, `5.04 MiB` at tip).
#[inline]
fn is_hot_mutable_key(key: &[u8]) -> bool {
    match key.first().copied() {
        Some(0x00 | 0x08) => true,
        Some(0x03) if key.len() >= 22 => matches!(key[21], 0x00 | 0x03 | 0x05 | 0x07),
        Some(0x04) if key.len() >= 22 => key[21] == 0x07,
        _ => false,
    }
}

#[derive(Clone)]
struct TraceRecord {
    hash: Hash,
    momentum_proto: Vec<u8>,
    user_patch_dump: Vec<u8>,
}

struct TraceDataset {
    records: Vec<TraceRecord>,
    real_addrs: Vec<[u8; 20]>,
    hot_keys: Vec<Vec<u8>>,
    early_logical_bytes: usize,
    tip_logical_bytes: usize,
    early_ops: usize,
    tip_ops: usize,
}

fn read_exact_u64_le<R: Read>(r: &mut R) -> io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn read_exact_u32_le<R: Read>(r: &mut R) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn load_trace(path: &Path) -> Result<TraceDataset, Box<dyn std::error::Error>> {
    let f = File::open(path)?;
    let mut r = BufReader::new(f);
    let mut magic = [0u8; 8];
    r.read_exact(&mut magic)?;
    if &magic != TRACE_MAGIC {
        return Err(format!("unexpected trace magic: {magic:?}").into());
    }
    let count = read_exact_u64_le(&mut r)? as usize;

    let mut records = Vec::with_capacity(count);
    let mut addr_set: BTreeSet<[u8; 20]> = BTreeSet::new();
    let mut hot_key_set: BTreeSet<Vec<u8>> = BTreeSet::new();
    let mut early_logical_bytes = 0usize;
    let mut tip_logical_bytes = 0usize;
    let mut early_ops = 0usize;
    let mut tip_ops = 0usize;

    for idx in 0..count {
        let _orig_height = read_exact_u64_le(&mut r)?;
        let patch_len = read_exact_u32_le(&mut r)? as usize;
        let mut raw_patch = vec![0u8; patch_len];
        r.read_exact(&mut raw_patch)?;

        let parsed = Patch::from_dump(&raw_patch)?;
        let mut mom_hash = Hash::ZERO;
        let mut momentum_proto = Vec::new();
        let mut user_patch = Patch::with_capacity(parsed.len());
        let mut ops = 0usize;

        for (k, opt_v) in parsed.iter() {
            ops += 1;
            match k.first().copied() {
                Some(0x00) => {
                    if let Some(v) = opt_v {
                        if let Ok(hh) = deserialize_hash_height(v) {
                            mom_hash = hh.hash;
                        }
                    }
                }
                Some(0x01) if k.len() == 33 => {
                    mom_hash = Hash::from_bytes(&k[1..33])?;
                }
                Some(0x02) if k.len() == 9 => {
                    if let Some(v) = opt_v {
                        momentum_proto = v.to_vec();
                    }
                }
                _ => {
                    if ((k.first() == Some(&0x03) || k.first() == Some(&0x04)) && k.len() >= 21)
                        || (k.first() == Some(&0x08) && k.len() == 21)
                    {
                        let mut addr = [0u8; 20];
                        addr.copy_from_slice(&k[1..21]);
                        addr_set.insert(addr);
                    }
                    if is_hot_mutable_key(k) {
                        hot_key_set.insert(k.to_vec());
                    }
                    match opt_v {
                        Some(v) => user_patch.put(k, v),
                        None => user_patch.delete(k),
                    }
                }
            }
        }

        if idx < EARLY_WINDOW_LEN {
            early_logical_bytes += patch_len;
            early_ops += ops;
        } else {
            tip_logical_bytes += patch_len;
            tip_ops += ops;
        }

        records.push(TraceRecord {
            hash: mom_hash,
            momentum_proto,
            user_patch_dump: user_patch.dump(),
        });
    }

    Ok(TraceDataset {
        records,
        real_addrs: addr_set.into_iter().collect(),
        hot_keys: hot_key_set.into_iter().collect(),
        early_logical_bytes,
        tip_logical_bytes,
        early_ops,
        tip_ops,
    })
}

// ---------------------------------------------------------------------------
// Deterministic Strictly-Sorted Bulk Preloader for Mainnet Tip-Scale Fixtures
// ---------------------------------------------------------------------------

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[inline]
fn fill_pseudo(buf: &mut [u8], seed: u64) {
    let mut s = seed;
    for chunk in buf.chunks_mut(8) {
        s = splitmix64(s);
        let bytes = s.to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
}

/// Generates a strictly increasing 32-byte key suffix spanning `[0, 2^256)` uniformly for
/// `idx in 0..total`, ensuring real random SHA3-256 hashes hit every leaf page uniformly.
#[inline]
fn fill_monotonic_hash32(dst: &mut [u8; 32], idx: usize, total: usize, seed: u64) {
    let hi = if total <= 1 {
        0u64
    } else {
        ((idx as u128 * u128::from(u64::MAX)) / (total as u128)) as u64
    };
    dst[0..8].copy_from_slice(&hi.to_be_bytes());
    let s1 = splitmix64(seed ^ (idx as u64));
    let s2 = splitmix64(s1);
    let s3 = splitmix64(s2);
    dst[8..16].copy_from_slice(&s1.to_le_bytes());
    dst[16..24].copy_from_slice(&s2.to_le_bytes());
    dst[24..32].copy_from_slice(&s3.to_le_bytes());
}

fn scale_count(tip_count: usize, scale_num: usize, scale_den: usize, min_nonzero: usize) -> usize {
    if scale_num == 0 || tip_count == 0 {
        return 0;
    }
    let scaled = ((tip_count as u128 * scale_num as u128) / scale_den as u128) as usize;
    scaled.max(min_nonzero.min(tip_count))
}

#[derive(Clone, Copy, Debug)]
struct PreloadPlan {
    target_scale: usize,
    mom_height_by_hash: usize,
    accounts: usize,
    acct_height_by_hash: usize,
    acct_block_by_height: usize,
    acct_balance: usize,
    contract_storage: usize,
    chain_plasma: usize,
    recv_marker: usize,
    mb_perm_unrecv: usize,
    mb_pending_live: usize,
    mb_block_recv: usize,
    mb_seq_header: usize,
    blk_confirm_height: usize,
    acct_header_by_hash: usize,
}

impl PreloadPlan {
    fn for_scale(target_scale: usize, mode: SplitMode) -> Self {
        if target_scale == 0 {
            return Self {
                target_scale: 0,
                mom_height_by_hash: 0,
                accounts: 0,
                acct_height_by_hash: 0,
                acct_block_by_height: 0,
                acct_balance: 0,
                contract_storage: 0,
                chain_plasma: 0,
                recv_marker: 0,
                mb_perm_unrecv: 0,
                mb_pending_live: 0,
                mb_block_recv: 0,
                mb_seq_header: 0,
                blk_confirm_height: 0,
                acct_header_by_hash: 0,
            };
        }
        let num = target_scale.min(TIP_TOTAL_LIVE_KEYS);
        let den = TIP_TOTAL_LIVE_KEYS;
        let include_hash = matches!(mode, SplitMode::FullRedb);
        let include_blocks = !matches!(mode, SplitMode::SplitHashAndBlocks);

        // Keep full 22,319 hot account table at >= 1M scale so hot mutable reads always reflect
        // mainnet's exact ~87K mutable account working set.
        let accounts = if num >= 1_000_000 {
            TIP_ACCOUNTS
        } else {
            scale_count(TIP_ACCOUNTS, num, den, 256)
        };
        let acct_balance = if num >= 1_000_000 {
            TIP_ACCT_BALANCE
        } else {
            scale_count(TIP_ACCT_BALANCE, num, den, 256)
        };
        let chain_plasma = if num >= 1_000_000 {
            TIP_CHAIN_PLASMA
        } else {
            scale_count(TIP_CHAIN_PLASMA, num, den, 128)
        };

        Self {
            target_scale,
            mom_height_by_hash: if include_hash {
                scale_count(TIP_MOM_HEIGHT_BY_HASH, num, den, 1)
            } else {
                0
            },
            accounts,
            acct_height_by_hash: if include_hash {
                scale_count(TIP_ACCT_HEIGHT_BY_HASH, num, den, 1)
            } else {
                0
            },
            acct_block_by_height: if include_blocks {
                scale_count(TIP_ACCT_BLOCK_BY_HEIGHT, num, den, 1)
            } else {
                0
            },
            acct_balance,
            contract_storage: scale_count(TIP_CONTRACT_STORAGE, num, den, 1),
            chain_plasma,
            recv_marker: if include_hash {
                scale_count(TIP_RECV_MARKER, num, den, 1)
            } else {
                0
            },
            mb_perm_unrecv: if include_hash {
                scale_count(TIP_MB_PERM_UNRECV, num, den, 1)
            } else {
                0
            },
            mb_pending_live: scale_count(TIP_MB_PENDING_LIVE, num, den, 1),
            mb_block_recv: if include_hash {
                scale_count(TIP_MB_BLOCK_RECV, num, den, 1)
            } else {
                0
            },
            mb_seq_header: scale_count(TIP_MB_SEQ_HEADER, num, den, 1),
            blk_confirm_height: if include_hash {
                scale_count(TIP_BLK_CONFIRM_HEIGHT, num, den, 1)
            } else {
                0
            },
            acct_header_by_hash: if include_hash {
                scale_count(TIP_ACCT_HEADER_BY_HASH, num, den, 1)
            } else {
                0
            },
        }
    }

    fn expected_keys(self) -> usize {
        if self.target_scale == 0 {
            return 0;
        }
        self.mom_height_by_hash
            + self.accounts // 0x03||0x00
            + self.acct_height_by_hash
            + self.acct_block_by_height
            + self.acct_balance
            + self.contract_storage
            + self.chain_plasma
            + self.recv_marker
            + 11 // 0x03||0x07
            + self.mb_perm_unrecv
            + self.mb_pending_live
            + self.mb_block_recv
            + 11 // 0x04||0x07
            + self.mb_seq_header
            + self.blk_confirm_height
            + self.accounts // 0x08
            + self.acct_header_by_hash
    }
}

/// Builds a strictly sorted address table of length `count` that includes all real addresses seen
/// in `kv_trace_alphanet.bin` plus synthetic uniformly distributed addresses.
fn build_sorted_accounts(real_addrs: &[[u8; 20]], target_count: usize) -> Vec<[u8; 20]> {
    let mut set: BTreeSet<[u8; 20]> = BTreeSet::new();
    // Ensure at least 11 embedded contract addresses (`0x01...`) exist.
    for i in 0..11u8 {
        let mut a = [0u8; 20];
        a[0] = 0x01;
        a[19] = i + 1;
        set.insert(a);
    }
    for &a in real_addrs {
        set.insert(a);
    }
    let mut idx = 0u64;
    while set.len() < target_count {
        let mut a = [0u8; 20];
        a[0] = 0x00; // user address byte
        let s1 = splitmix64(0x1111_2222_3333_4444 ^ idx);
        let s2 = splitmix64(s1);
        let s3 = splitmix64(s2);
        a[1..9].copy_from_slice(&s1.to_be_bytes());
        a[9..17].copy_from_slice(&s2.to_be_bytes());
        a[17..20].copy_from_slice(&s3.to_be_bytes()[..3]);
        set.insert(a);
        idx += 1;
    }
    set.into_iter().take(target_count).collect()
}

fn preload_redb_fixture(
    fixture_dir: &Path,
    plan: PreloadPlan,
    real_addrs: &[[u8; 20]],
) -> Result<(usize, u64, Duration), Box<dyn std::error::Error>> {
    if fixture_dir.exists() {
        fs::remove_dir_all(fixture_dir)?;
    }
    fs::create_dir_all(fixture_dir)?;

    let t0 = Instant::now();
    let db_path = fixture_dir.join("state.db");
    let db: Database = Builder::new().set_cache_size(1024 * MIB).create(&db_path)?;

    let nom_def: TableDefinition<&[u8], &[u8]> = TableDefinition::new(TableId::NomState.name());
    let meta_def: TableDefinition<&[u8], &[u8]> = TableDefinition::new(TableId::NomMeta.name());
    let cache_def: TableDefinition<&[u8], &[u8]> = TableDefinition::new(TableId::ChainCache.name());
    let rb_def: TableDefinition<&[u8], &[u8]> = TableDefinition::new(TableId::ChainCacheRb.name());
    let cons_def: TableDefinition<&[u8], &[u8]> = TableDefinition::new(TableId::Consensus.name());

    {
        let mut tx = db.begin_write()?;
        tx.set_durability(Durability::None)?;
        let _ = tx.open_table(nom_def)?;
        let mut meta = tx.open_table(meta_def)?;
        meta.insert(COMMIT_TX_ID_KEY, 1u64.to_be_bytes().as_slice())?;
        let _ = tx.open_table(cache_def)?;
        let _ = tx.open_table(rb_def)?;
        let _ = tx.open_table(cons_def)?;
        drop(meta);
        tx.commit()?;
    }

    if plan.target_scale == 0 {
        let mut tx = db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        tx.commit()?;
        let sz = fs::metadata(&db_path)?.len();
        return Ok((0, sz, t0.elapsed()));
    }

    let accounts = build_sorted_accounts(real_addrs, plan.accounts);
    let embedded_indices: Vec<usize> = accounts
        .iter()
        .enumerate()
        .filter(|(_, a)| a[0] == 0x01)
        .map(|(i, _)| i)
        .take(11)
        .collect();
    let emb_count = embedded_indices.len().max(1);

    // Pre-allocate reusable value buffers matching exact mainnet average value lengths.
    let mut val_8 = [0u8; 8];
    let mut val_32 = [0u8; 32];
    let mut val_38 = [0u8; 38];
    let mut val_65 = [0u8; 65];
    let mut val_66 = [0u8; 66];
    let mut val_441 = [0u8; 441];
    fill_pseudo(&mut val_8, 101);
    fill_pseudo(&mut val_32, 102);
    fill_pseudo(&mut val_38, 103);
    fill_pseudo(&mut val_65, 104);
    fill_pseudo(&mut val_66, 105);
    fill_pseudo(&mut val_441, 106);

    const CHUNK_KEYS: usize = 2_000_000;
    let mut total_inserted = 0usize;

    type ChunkFn<'a> =
        &'a mut dyn FnMut(&mut redb::Table<&[u8], &[u8]>) -> Result<usize, redb::Error>;
    let run_tx = |f: ChunkFn<'_>| -> Result<usize, Box<dyn std::error::Error>> {
        let mut tx = db.begin_write()?;
        tx.set_durability(Durability::None)?;
        let n = {
            let mut table = tx.open_table(nom_def)?;
            f(&mut table)?
        };
        tx.commit()?;
        Ok(n)
    };

    // 1. Prefix 0x01 || hash[32] -> be_u64(height) (33B -> 8B)
    for start in (0..plan.mom_height_by_hash).step_by(CHUNK_KEYS) {
        let end = (start + CHUNK_KEYS).min(plan.mom_height_by_hash);
        total_inserted += run_tx(&mut |table| {
            let mut k = [0u8; 33];
            k[0] = 0x01;
            let mut h32 = [0u8; 32];
            for i in start..end {
                fill_monotonic_hash32(&mut h32, i, plan.mom_height_by_hash, 0x0101_0101);
                k[1..33].copy_from_slice(&h32);
                let v = ((i as u64) + 1).to_be_bytes();
                table.insert(k.as_slice(), v.as_slice())?;
            }
            Ok(end - start)
        })?;
    }

    // Helper: split `total` items across `buckets` deterministically so sum == total.
    let bucket_share = |total: usize, idx: usize, buckets: usize| -> usize {
        if buckets == 0 {
            return 0;
        }
        let base = total / buckets;
        let rem = total % buckets;
        base + usize::from(idx < rem)
    };

    // Map account index -> embedded rank (`Some(0..emb_count)` if embedded contract).
    let mut emb_rank_of = vec![None; accounts.len()];
    for (rank, &ai) in embedded_indices.iter().enumerate() {
        emb_rank_of[ai] = Some(rank);
    }

    // 2. Prefix 0x03 || addr[20] || sub || ... (strictly ascending by addr, then sub, then suffix)
    {
        let n_acct = accounts.len();
        let mut ai = 0usize;
        while ai < n_acct {
            let start_ai = ai;
            let mut approx = 0usize;
            while ai < n_acct && (approx == 0 || approx < CHUNK_KEYS) {
                approx += 1
                    + bucket_share(plan.acct_height_by_hash, ai, n_acct)
                    + bucket_share(plan.acct_block_by_height, ai, n_acct)
                    + bucket_share(plan.acct_balance, ai, n_acct)
                    + emb_rank_of[ai].map_or(0, |er| {
                        bucket_share(plan.contract_storage, er, emb_count) + 1
                    })
                    + usize::from(ai < plan.chain_plasma)
                    + bucket_share(plan.recv_marker, ai, n_acct);
                ai += 1;
            }
            let end_ai = ai;
            total_inserted += run_tx(&mut |table| {
                let mut n = 0usize;
                let mut k22 = [0u8; 22];
                let mut k30 = [0u8; 30];
                let mut k32 = [0u8; 32];
                let mut k51 = [0u8; 51];
                let mut k54 = [0u8; 54];
                k22[0] = 0x03;
                k30[0] = 0x03;
                k32[0] = 0x03;
                k51[0] = 0x03;
                k54[0] = 0x03;
                let mut h32 = [0u8; 32];

                for (offset, addr) in accounts[start_ai..end_ai].iter().enumerate() {
                    let cur_ai = start_ai + offset;
                    let this_emb_rank = emb_rank_of[cur_ai];

                    // 0x03 || addr || 0x00 (account frontier, 22B -> 38B)
                    k22[1..21].copy_from_slice(addr);
                    k22[21] = 0x00;
                    table.insert(k22.as_slice(), val_38.as_slice())?;
                    n += 1;

                    // 0x03 || addr || 0x01 || hash[32] (account block height by hash, 54B -> 8B)
                    let n_01 = bucket_share(plan.acct_height_by_hash, cur_ai, n_acct);
                    if n_01 > 0 {
                        k54[1..21].copy_from_slice(addr);
                        k54[21] = 0x01;
                        for j in 0..n_01 {
                            fill_monotonic_hash32(&mut h32, j, n_01, 0x0301_0000 ^ (cur_ai as u64));
                            k54[22..54].copy_from_slice(&h32);
                            table.insert(k54.as_slice(), val_8.as_slice())?;
                            n += 1;
                        }
                    }

                    // 0x03 || addr || 0x02 || be_u64(h) (account block proto by height, 30B -> 441B)
                    let n_02 = bucket_share(plan.acct_block_by_height, cur_ai, n_acct);
                    if n_02 > 0 {
                        k30[1..21].copy_from_slice(addr);
                        k30[21] = 0x02;
                        for j in 0..n_02 {
                            k30[22..30].copy_from_slice(&((j as u64) + 1).to_be_bytes());
                            table.insert(k30.as_slice(), val_441.as_slice())?;
                            n += 1;
                        }
                    }

                    // 0x03 || addr || 0x03 || zts[10] (balances, 32B -> 32B)
                    let n_03 = bucket_share(plan.acct_balance, cur_ai, n_acct);
                    if n_03 > 0 {
                        k32[1..21].copy_from_slice(addr);
                        k32[21] = 0x03;
                        for j in 0..n_03 {
                            k32[22..30].copy_from_slice(&(j as u64).to_be_bytes());
                            k32[30] = 0;
                            k32[31] = 1;
                            table.insert(k32.as_slice(), val_32.as_slice())?;
                            n += 1;
                        }
                    }

                    // 0x03 || addr || 0x04 || slot[29] (embedded contract storage, 51B -> 66B)
                    if let Some(er) = this_emb_rank {
                        let n_04 = bucket_share(plan.contract_storage, er, emb_count);
                        k51[1..21].copy_from_slice(addr);
                        k51[21] = 0x04;
                        for j in 0..n_04 {
                            fill_monotonic_hash32(&mut h32, j, n_04, 0x0304_0000 ^ (er as u64));
                            k51[22..51].copy_from_slice(&h32[..29]);
                            table.insert(k51.as_slice(), val_66.as_slice())?;
                            n += 1;
                        }
                    }

                    // 0x03 || addr || 0x05 (chain plasma, 22B -> 32B)
                    if cur_ai < plan.chain_plasma {
                        k22[1..21].copy_from_slice(addr);
                        k22[21] = 0x05;
                        table.insert(k22.as_slice(), val_32.as_slice())?;
                        n += 1;
                    }

                    // 0x03 || addr || 0x06 || hash[32] (received marker, 54B -> 8B)
                    let n_06 = bucket_share(plan.recv_marker, cur_ai, n_acct);
                    if n_06 > 0 {
                        k54[1..21].copy_from_slice(addr);
                        k54[21] = 0x06;
                        for j in 0..n_06 {
                            fill_monotonic_hash32(&mut h32, j, n_06, 0x0306_0000 ^ (cur_ai as u64));
                            k54[22..54].copy_from_slice(&h32);
                            table.insert(k54.as_slice(), val_8.as_slice())?;
                            n += 1;
                        }
                    }

                    // 0x03 || addr || 0x07 (sequencer lastReceived, 22B -> 8B)
                    if this_emb_rank.is_some() {
                        k22[1..21].copy_from_slice(addr);
                        k22[21] = 0x07;
                        table.insert(k22.as_slice(), val_8.as_slice())?;
                        n += 1;
                    }
                }
                Ok(n)
            })?;
        }
    }

    // 3. Prefix 0x04 || addr[20] || sub || ... (strictly ascending by addr, then sub, then suffix)
    {
        let n_acct = accounts.len();
        let mut ai = 0usize;
        while ai < n_acct {
            let start_ai = ai;
            let mut approx = 0usize;
            while ai < n_acct && (approx == 0 || approx < CHUNK_KEYS) {
                approx += bucket_share(plan.mb_perm_unrecv, ai, n_acct)
                    + bucket_share(plan.mb_pending_live, ai, n_acct)
                    + bucket_share(plan.mb_block_recv, ai, n_acct)
                    + emb_rank_of[ai]
                        .map_or(0, |er| bucket_share(plan.mb_seq_header, er, emb_count) + 1);
                ai += 1;
            }
            let end_ai = ai;
            total_inserted += run_tx(&mut |table| {
                let mut n = 0usize;
                let mut k22 = [0u8; 22];
                let mut k30 = [0u8; 30];
                let mut k54 = [0u8; 54];
                k22[0] = 0x04;
                k30[0] = 0x04;
                k54[0] = 0x04;
                let mut h32 = [0u8; 32];

                for (offset, addr) in accounts[start_ai..end_ai].iter().enumerate() {
                    let cur_ai = start_ai + offset;
                    let this_emb_rank = emb_rank_of[cur_ai];

                    // 0x04 || addr || 0x04 || hash[32] (permanent unreceived index, 54B -> 8B)
                    let n_04 = bucket_share(plan.mb_perm_unrecv, cur_ai, n_acct);
                    if n_04 > 0 {
                        k54[1..21].copy_from_slice(addr);
                        k54[21] = 0x04;
                        for j in 0..n_04 {
                            fill_monotonic_hash32(&mut h32, j, n_04, 0x0404_0000 ^ (cur_ai as u64));
                            k54[22..54].copy_from_slice(&h32);
                            table.insert(k54.as_slice(), val_8.as_slice())?;
                            n += 1;
                        }
                    }

                    // 0x04 || addr || 0x05 || hash[32] (live pending sends, 54B -> 8B)
                    let n_05 = bucket_share(plan.mb_pending_live, cur_ai, n_acct);
                    if n_05 > 0 {
                        k54[1..21].copy_from_slice(addr);
                        k54[21] = 0x05;
                        for j in 0..n_05 {
                            fill_monotonic_hash32(&mut h32, j, n_05, 0x0405_0000 ^ (cur_ai as u64));
                            k54[22..54].copy_from_slice(&h32);
                            table.insert(k54.as_slice(), val_8.as_slice())?;
                            n += 1;
                        }
                    }

                    // 0x04 || addr || 0x06 || hash[32] (blockWhichReceives, 54B -> 66B)
                    let n_06 = bucket_share(plan.mb_block_recv, cur_ai, n_acct);
                    if n_06 > 0 {
                        k54[1..21].copy_from_slice(addr);
                        k54[21] = 0x06;
                        for j in 0..n_06 {
                            fill_monotonic_hash32(&mut h32, j, n_06, 0x0406_0000 ^ (cur_ai as u64));
                            k54[22..54].copy_from_slice(&h32);
                            table.insert(k54.as_slice(), val_66.as_slice())?;
                            n += 1;
                        }
                    }

                    // 0x04 || addr || 0x07 (sequencer numInserted, 22B -> 8B)
                    if this_emb_rank.is_some() {
                        k22[1..21].copy_from_slice(addr);
                        k22[21] = 0x07;
                        table.insert(k22.as_slice(), val_8.as_slice())?;
                        n += 1;
                    }

                    // 0x04 || addr || 0x08 || be_u64(h) (sequencer header by height, 30B -> 65B)
                    if let Some(er) = this_emb_rank {
                        let n_08 = bucket_share(plan.mb_seq_header, er, emb_count);
                        k30[1..21].copy_from_slice(addr);
                        k30[21] = 0x08;
                        for j in 0..n_08 {
                            k30[22..30].copy_from_slice(&((j as u64) + 1).to_be_bytes());
                            table.insert(k30.as_slice(), val_65.as_slice())?;
                            n += 1;
                        }
                    }
                }
                Ok(n)
            })?;
        }
    }

    // 4. Prefix 0x05 || hash[32] (block confirm height, 33B -> 8B)
    for start in (0..plan.blk_confirm_height).step_by(CHUNK_KEYS) {
        let end = (start + CHUNK_KEYS).min(plan.blk_confirm_height);
        total_inserted += run_tx(&mut |table| {
            let mut k = [0u8; 33];
            k[0] = 0x05;
            let mut h32 = [0u8; 32];
            for i in start..end {
                fill_monotonic_hash32(&mut h32, i, plan.blk_confirm_height, 0x0505_0505);
                k[1..33].copy_from_slice(&h32);
                table.insert(k.as_slice(), val_8.as_slice())?;
            }
            Ok(end - start)
        })?;
    }

    // 5. Prefix 0x08 || addr[20] (ZNN balance mirror, 21B -> 32B)
    total_inserted += run_tx(&mut |table| {
        let mut k = [0u8; 21];
        k[0] = 0x08;
        for addr in &accounts {
            k[1..21].copy_from_slice(addr);
            table.insert(k.as_slice(), val_32.as_slice())?;
        }
        Ok(accounts.len())
    })?;

    // 6. Prefix 0x09 || hash[32] (account header by hash, 33B -> 66B)
    for start in (0..plan.acct_header_by_hash).step_by(CHUNK_KEYS) {
        let end = (start + CHUNK_KEYS).min(plan.acct_header_by_hash);
        total_inserted += run_tx(&mut |table| {
            let mut k = [0u8; 33];
            k[0] = 0x09;
            let mut h32 = [0u8; 32];
            for i in start..end {
                fill_monotonic_hash32(&mut h32, i, plan.acct_header_by_hash, 0x0909_0909);
                k[1..33].copy_from_slice(&h32);
                table.insert(k.as_slice(), val_66.as_slice())?;
            }
            Ok(end - start)
        })?;
    }

    // Final durable commit so fixture is clean on disk.
    let mut final_tx = db.begin_write()?;
    final_tx.set_durability(Durability::Immediate)?;
    final_tx.commit()?;
    drop(db);

    let db_bytes = fs::metadata(&db_path)?.len();
    Ok((total_inserted, db_bytes, t0.elapsed()))
}

// ---------------------------------------------------------------------------
// Instrumented StateBackend Wrapper (Real RedbEngine + Exact Timing + A/B Split)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct BackendMetrics {
    commit_latencies_us: Mutex<Vec<u64>>,
    diverted_sync_us: Mutex<Vec<u64>>,
    redb_ops: AtomicU64,
    diverted_ops: AtomicU64,
    diverted_bytes: AtomicU64,
    snap_reads_total: AtomicU64,
    snap_reads_hash: AtomicU64,
    snap_reads_other: AtomicU64,
    snap_read_ns: AtomicU64,
}

struct InstrumentedSnapshot {
    inner: Arc<dyn StateSnapshot>,
    mode: SplitMode,
    metrics: Arc<BackendMetrics>,
}

impl StateSnapshot for InstrumentedSnapshot {
    fn tx_id(&self) -> u64 {
        self.inner.tx_id()
    }

    fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        if table == TableId::NomState && self.mode.is_diverted_key(key) {
            // In split-index mode, write-once diverted keys are indexed outside redb.
            self.metrics
                .snap_reads_total
                .fetch_add(1, Ordering::Relaxed);
            self.metrics.snap_reads_hash.fetch_add(1, Ordering::Relaxed);
            return Ok(None);
        }
        let t0 = Instant::now();
        let res = self.inner.get(table, key);
        let dt = t0.elapsed().as_nanos() as u64;
        self.metrics.snap_read_ns.fetch_add(dt, Ordering::Relaxed);
        self.metrics
            .snap_reads_total
            .fetch_add(1, Ordering::Relaxed);
        if table == TableId::NomState && is_write_once_hash_key(key) {
            self.metrics.snap_reads_hash.fetch_add(1, Ordering::Relaxed);
        } else {
            self.metrics
                .snap_reads_other
                .fetch_add(1, Ordering::Relaxed);
        }
        res
    }

    fn range(&self, table: TableId, start: &[u8], end: &[u8]) -> Result<KvIter, StoreError> {
        self.inner.range(table, start, end)
    }
}

struct InstrumentedBackend {
    inner: RedbEngine,
    mode: SplitMode,
    metrics: Arc<BackendMetrics>,
    diverted_log: Option<Mutex<File>>,
}

impl InstrumentedBackend {
    fn open(
        dir: &Path,
        cache_bytes: usize,
        mode: SplitMode,
    ) -> Result<(Self, Arc<BackendMetrics>), StoreError> {
        let inner = RedbEngine::open(dir, cache_bytes)?;
        let diverted_log = if mode == SplitMode::FullRedb {
            None
        } else {
            let f = OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("diverted_index.log"))?;
            Some(Mutex::new(f))
        };
        let metrics = Arc::new(BackendMetrics::default());
        Ok((
            Self {
                inner,
                mode,
                metrics: Arc::clone(&metrics),
                diverted_log,
            },
            metrics,
        ))
    }
}

impl StateBackend for InstrumentedBackend {
    fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
        let inner = self.inner.snapshot()?;
        Ok(Arc::new(InstrumentedSnapshot {
            inner,
            mode: self.mode,
            metrics: Arc::clone(&self.metrics),
        }))
    }

    fn commit_batch(&self, mut batch: WriteBatch) -> Result<u64, StoreError> {
        if self.mode != SplitMode::FullRedb {
            let nom_ops = std::mem::take(&mut batch.ops[TableId::NomState.idx()]);
            let mut kept = Vec::with_capacity(nom_ops.len());
            let mut append_buf = Vec::new();
            let mut div_count = 0u64;

            for op in nom_ops {
                if self.mode.is_diverted_key(op.key()) {
                    div_count += 1;
                    match &op {
                        TableWrite::Put(k, v) => {
                            append_buf.push(1u8);
                            append_buf.extend_from_slice(&(k.len() as u32).to_le_bytes());
                            append_buf.extend_from_slice(&(v.len() as u32).to_le_bytes());
                            append_buf.extend_from_slice(k);
                            append_buf.extend_from_slice(v);
                        }
                        TableWrite::Delete(k) => {
                            append_buf.push(0u8);
                            append_buf.extend_from_slice(&(k.len() as u32).to_le_bytes());
                            append_buf.extend_from_slice(k);
                        }
                    }
                } else {
                    kept.push(op);
                }
            }
            batch.ops[TableId::NomState.idx()] = kept;

            if !append_buf.is_empty() {
                let td = Instant::now();
                if let Some(ref log_mtx) = self.diverted_log {
                    let mut f = log_mtx.lock().expect("diverted_log lock");
                    f.write_all(&append_buf)?;
                    f.sync_data()?;
                }
                self.metrics
                    .diverted_sync_us
                    .lock()
                    .expect("metrics lock")
                    .push(td.elapsed().as_micros() as u64);
                self.metrics
                    .diverted_ops
                    .fetch_add(div_count, Ordering::Relaxed);
                self.metrics
                    .diverted_bytes
                    .fetch_add(append_buf.len() as u64, Ordering::Relaxed);
            }
        }

        self.metrics
            .redb_ops
            .fetch_add(batch.len() as u64, Ordering::Relaxed);
        let t0 = Instant::now();
        let tx_id = self.inner.commit_batch(batch)?;
        let elapsed_us = t0.elapsed().as_micros() as u64;
        self.metrics
            .commit_latencies_us
            .lock()
            .expect("metrics lock")
            .push(elapsed_us);
        Ok(tx_id)
    }
}

// ---------------------------------------------------------------------------
// Zero-Unsafe macOS Kernel I/O & Memory Telemetry (`proc_pid_rusage`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
struct ProcIoSample {
    phys_footprint: u64,
    disk_read_bytes: u64,
    disk_write_bytes: u64,
    logical_write_bytes: u64,
    max_phys_footprint: u64,
}

fn sample_proc_io() -> Option<ProcIoSample> {
    #[cfg(target_os = "macos")]
    {
        let pid = std::process::id();
        let script = format!(
            "import ctypes; lib=ctypes.CDLL('/usr/lib/libSystem.B.dylib'); \
             b=(ctypes.c_uint64*40)(); rc=lib.proc_pid_rusage({pid},4,b); \
             print(rc,b[9],b[18],b[19],b[29],b[30])"
        );
        let out = Command::new("python3")
            .args(["-c", &script])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8(out.stdout).ok()?;
        let nums: Vec<u64> = s
            .split_whitespace()
            .filter_map(|p| p.parse::<u64>().ok())
            .collect();
        if nums.len() == 6 && nums[0] == 0 {
            return Some(ProcIoSample {
                phys_footprint: nums[1],
                disk_read_bytes: nums[2],
                disk_write_bytes: nums[3],
                logical_write_bytes: nums[4],
                max_phys_footprint: nums[5],
            });
        }
        None
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

fn clone_file_fast(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(status) = Command::new("cp").arg("-c").arg(src).arg(dst).status() {
            if status.success() {
                return Ok(());
            }
        }
    }
    fs::copy(src, dst)?;
    Ok(())
}

fn dir_total_bytes(dir: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    let mut sum = 0u64;
    for entry in rd.flatten() {
        let path = entry.path();
        if let Ok(meta) = entry.metadata() {
            if meta.is_file() {
                sum += meta.len();
            } else if meta.is_dir() {
                sum += dir_total_bytes(&path);
            }
        }
    }
    sum
}

fn percentile_us(sorted: &[u64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = (((sorted.len() - 1) as f64) * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)] as f64
}

#[derive(Clone)]
struct BenchRunResult {
    scale_label: String,
    preloaded_keys: usize,
    mode: SplitMode,
    batch_size: usize,
    max_age_ms: u64,
    hot_cache_mib: usize,
    redb_cache_mib: usize,
    total_mom_s: f64,
    early_mom_s: f64,
    tip_mom_s: f64,
    kv_ops_s: f64,
    commits: usize,
    commit_p50_ms: f64,
    commit_p99_ms: f64,
    commit_max_ms: f64,
    commit_sum_ms: f64,
    diverted_sync_sum_ms: f64,
    snap_read_sum_ms: f64,
    snap_reads_hash: u64,
    snap_reads_other: u64,
    db_initial_mib: f64,
    db_delta_mib: f64,
    history_mib: f64,
    diverted_mib: f64,
    os_logical_write_mib: f64,
    os_disk_write_mib: f64,
    os_disk_read_mib: f64,
    write_amp_logical: f64,
    write_amp_disk: f64,
    cur_rss_mib: f64,
    peak_rss_mib: f64,
    used_proc_rusage: bool,
    replay_cache_hit_pct: f64,
    hot_probe_hit_pct: f64,
    hot_probe_ns_per_get: f64,
}

#[allow(clippy::too_many_arguments)]
fn run_single_bench(
    dataset: &TraceDataset,
    fixture_db: &Path,
    run_dir: &Path,
    scale_label: &str,
    preloaded_keys: usize,
    mode: SplitMode,
    batch_size: usize,
    max_age: Duration,
    hot_cache_mib: usize,
    redb_cache_mib: usize,
) -> Result<BenchRunResult, Box<dyn std::error::Error>> {
    if run_dir.exists() {
        fs::remove_dir_all(run_dir)?;
    }
    fs::create_dir_all(run_dir)?;

    let run_db_path = run_dir.join("state.db");
    clone_file_fast(fixture_db, &run_db_path)?;
    let db_initial_bytes = fs::metadata(&run_db_path)?.len();

    let (backend, metrics) = InstrumentedBackend::open(run_dir, redb_cache_mib * MIB, mode)?;
    let height_log = Arc::new(HeightLog::open_with(run_dir, HeightLogConfig::default())?);

    let cfg = StoreConfig {
        hot_cache_bytes: hot_cache_mib * MIB,
        redb_cache_bytes: redb_cache_mib * MIB,
        height_log: HeightLogConfig::default(),
        flush_policy: FlushPolicy {
            max_count: batch_size,
            max_staged_bytes: DEFAULT_FLUSH_MAX_STAGED_BYTES,
            max_age,
        },
    };
    let mut store = VersionedStore::from_parts(Arc::new(backend), height_log, cfg)?;

    let io_before = sample_proc_io();
    let t_start = Instant::now();
    let mut t_early_end = t_start;

    for (idx, rec) in dataset.records.iter().enumerate() {
        let h = (idx as u64) + 1;
        let nom_patch = Patch::from_dump(&rec.user_patch_dump)?;
        let input = MomentumCommitInput::nom_only(
            HashHeight::new(rec.hash, h),
            rec.momentum_proto.clone(),
            nom_patch,
        );
        store.stage_momentum(input)?;
        if idx + 1 == EARLY_WINDOW_LEN {
            store.drain()?;
            t_early_end = Instant::now();
        }
    }
    store.drain()?;
    let t_end = Instant::now();
    let io_after = sample_proc_io();

    let replay_stats = store.hot_cache().stats();
    let replay_hits = replay_stats.hits_present + replay_stats.hits_absent;
    let replay_probes = replay_hits + replay_stats.misses + replay_stats.stale_tx;
    let replay_cache_hit_pct = if replay_probes > 0 {
        (replay_hits as f64 * 100.0) / (replay_probes as f64)
    } else {
        0.0
    };

    // Measure hot mutable read performance on the committed tip FrontierView.
    let (hot_probe_hit_pct, hot_probe_ns_per_get) = run_hot_read_probe(&store, &dataset.hot_keys)?;

    store.stop()?;

    let db_final_bytes = fs::metadata(&run_db_path)?.len();
    let history_bytes = dir_total_bytes(&run_dir.join("history"));
    let diverted_bytes = fs::metadata(run_dir.join("diverted_index.log"))
        .map(|m| m.len())
        .unwrap_or(0);

    let early_wall_s = (t_early_end - t_start).as_secs_f64();
    let tip_wall_s = (t_end - t_early_end).as_secs_f64();
    let total_wall_s = (t_end - t_start).as_secs_f64();

    let total_moms = dataset.records.len() as f64;
    let early_moms = EARLY_WINDOW_LEN as f64;
    let tip_moms = (dataset.records.len() - EARLY_WINDOW_LEN) as f64;
    let total_ops = (dataset.early_ops + dataset.tip_ops) as f64;
    let logical_patch_bytes = (dataset.early_logical_bytes + dataset.tip_logical_bytes) as f64;

    let mut commit_us = metrics.commit_latencies_us.lock().expect("lock").clone();
    commit_us.sort_unstable();
    let commits = commit_us.len();
    let commit_p50_ms = percentile_us(&commit_us, 0.50) / 1000.0;
    let commit_p99_ms = percentile_us(&commit_us, 0.99) / 1000.0;
    let commit_max_ms = commit_us.last().copied().unwrap_or(0) as f64 / 1000.0;
    let commit_sum_ms = commit_us.iter().sum::<u64>() as f64 / 1000.0;
    let diverted_sync_sum_ms = metrics
        .diverted_sync_us
        .lock()
        .expect("lock")
        .iter()
        .sum::<u64>() as f64
        / 1000.0;

    let (os_log_w, os_disk_w, os_disk_r, cur_rss, peak_rss, used_proc_rusage) =
        match (io_before, io_after) {
            (Some(b), Some(a)) => (
                a.logical_write_bytes.saturating_sub(b.logical_write_bytes) as f64,
                a.disk_write_bytes.saturating_sub(b.disk_write_bytes) as f64,
                a.disk_read_bytes.saturating_sub(b.disk_read_bytes) as f64,
                a.phys_footprint as f64 / (MIB as f64),
                a.max_phys_footprint as f64 / (MIB as f64),
                true,
            ),
            _ => (
                (db_final_bytes.saturating_sub(db_initial_bytes) + history_bytes + diverted_bytes)
                    as f64,
                (db_final_bytes.saturating_sub(db_initial_bytes) + history_bytes + diverted_bytes)
                    as f64,
                0.0,
                0.0,
                0.0,
                false,
            ),
        };

    // Clean up this temporary run directory immediately to keep scratch usage small.
    fs::remove_dir_all(run_dir)?;

    Ok(BenchRunResult {
        scale_label: scale_label.to_string(),
        preloaded_keys,
        mode,
        batch_size,
        max_age_ms: max_age.as_millis() as u64,
        hot_cache_mib,
        redb_cache_mib,
        total_mom_s: total_moms / total_wall_s,
        early_mom_s: early_moms / early_wall_s,
        tip_mom_s: tip_moms / tip_wall_s,
        kv_ops_s: total_ops / total_wall_s,
        commits,
        commit_p50_ms,
        commit_p99_ms,
        commit_max_ms,
        commit_sum_ms,
        diverted_sync_sum_ms,
        snap_read_sum_ms: metrics.snap_read_ns.load(Ordering::Relaxed) as f64 / 1_000_000.0,
        snap_reads_hash: metrics.snap_reads_hash.load(Ordering::Relaxed),
        snap_reads_other: metrics.snap_reads_other.load(Ordering::Relaxed),
        db_initial_mib: db_initial_bytes as f64 / (MIB as f64),
        db_delta_mib: (db_final_bytes as f64 - db_initial_bytes as f64) / (MIB as f64),
        history_mib: history_bytes as f64 / (MIB as f64),
        diverted_mib: diverted_bytes as f64 / (MIB as f64),
        os_logical_write_mib: os_log_w / (MIB as f64),
        os_disk_write_mib: os_disk_w / (MIB as f64),
        os_disk_read_mib: os_disk_r / (MIB as f64),
        write_amp_logical: os_log_w / logical_patch_bytes,
        write_amp_disk: os_disk_w / logical_patch_bytes,
        cur_rss_mib: cur_rss,
        peak_rss_mib: peak_rss,
        used_proc_rusage,
        replay_cache_hit_pct,
        hot_probe_hit_pct,
        hot_probe_ns_per_get,
    })
}

/// Probes hot mutable keys (`0x03||{0x00,0x03,0x05,0x07}`, `0x04||0x07`, `0x08`) through
/// [`FrontierView::get`] to measure post-replay [`HotStateCache`] hit rate and `ns/get`.
fn run_hot_read_probe(
    store: &VersionedStore,
    hot_keys: &[Vec<u8>],
) -> Result<(f64, f64), StoreError> {
    if hot_keys.is_empty() {
        return Ok((0.0, 0.0));
    }
    let view = store.frontier_view();
    let cache: Arc<HotStateCache> = store.hot_cache();
    let before = cache.stats();

    let rounds = (100_000 / hot_keys.len()).clamp(1, 50);
    let total_reads = rounds * hot_keys.len();
    let t0 = Instant::now();
    let mut checksum = 0usize;
    for _ in 0..rounds {
        for k in hot_keys {
            if let Some(v) = view.get(TableId::NomState, k)? {
                checksum = checksum.wrapping_add(v.len());
            }
        }
    }
    let dt_ns = t0.elapsed().as_nanos() as f64;
    std::hint::black_box(checksum);

    let after = cache.stats();
    let hits =
        (after.hits_present - before.hits_present) + (after.hits_absent - before.hits_absent);
    let misses = (after.misses - before.misses) + (after.stale_tx - before.stale_tx);
    let hit_pct = if hits + misses > 0 {
        (hits as f64 * 100.0) / ((hits + misses) as f64)
    } else {
        0.0
    };
    Ok((hit_pct, dt_ns / (total_reads as f64)))
}

/// Standalone `HeightLog` micro-benchmark measuring pure `append_batch` + `fdatasync` speed and size
/// across the 20,000 real mainnet records at batch sizes `{256, 1024, 4096}`.
fn run_height_log_isolated(
    dataset: &TraceDataset,
    work_dir: &Path,
    batches: &[usize],
) -> Result<(), Box<dyn std::error::Error>> {
    println!(
        "\n=== Isolated HeightLog Append + fdatasync Benchmark (20,000 real mainnet records) ==="
    );
    println!(
        "| Batch | Wall (s) | Throughput (mom/s) | p50 batch (ms) | p99 batch (ms) | On-Disk (MiB) | OS Disk W (MiB) | Write Amp |"
    );
    println!("|---:|---:|---:|---:|---:|---:|---:|---:|");

    let logical_bytes = (dataset.early_logical_bytes + dataset.tip_logical_bytes) as f64;
    let dummy_rb = [0u8; 280]; // mainnet avg 0x77 rollback patch size = 280.9 B

    for &batch in batches {
        let dir = work_dir.join(format!("hlog_iso_{batch}"));
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        fs::create_dir_all(&dir)?;

        let log = HeightLog::open_with(&dir, HeightLogConfig::default())?;
        let io0 = sample_proc_io();
        let mut batch_us = Vec::new();
        let t0 = Instant::now();

        let mut i = 0usize;
        while i < dataset.records.len() {
            let end = (i + batch).min(dataset.records.len());
            let refs: Vec<zenon_store::HeightRecordRef<'_>> = (i..end)
                .map(|j| zenon_store::HeightRecordRef {
                    height: (j as u64) + 1,
                    momentum: &dataset.records[j].momentum_proto,
                    patch: &dataset.records[j].user_patch_dump,
                    rollback: &dummy_rb,
                })
                .collect();
            let tb = Instant::now();
            log.append_batch(&refs)?;
            batch_us.push(tb.elapsed().as_micros() as u64);
            i = end;
        }
        let wall_s = t0.elapsed().as_secs_f64();
        let io1 = sample_proc_io();
        let disk_sz = dir_total_bytes(&dir.join("history")) as f64 / (MIB as f64);
        let os_disk_w = match (io0, io1) {
            (Some(a), Some(b)) => b.disk_write_bytes.saturating_sub(a.disk_write_bytes) as f64,
            _ => disk_sz * (MIB as f64),
        };
        batch_us.sort_unstable();
        println!(
            "| {:>5} | {:>8.3} | {:>18.1} | {:>14.3} | {:>14.3} | {:>13.2} | {:>15.2} | {:>8.2}x |",
            batch,
            wall_s,
            dataset.records.len() as f64 / wall_s,
            percentile_us(&batch_us, 0.50) / 1000.0,
            percentile_us(&batch_us, 0.99) / 1000.0,
            disk_sz,
            os_disk_w / (MIB as f64),
            os_disk_w / logical_bytes,
        );
        drop(log);
        fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

struct CliArgs {
    trace_path: PathBuf,
    work_dir: PathBuf,
    scales: Vec<(String, usize)>,
    explicit_modes: Option<Vec<SplitMode>>,
    batches: Vec<usize>,
    max_age_ms: u64,
    hot_caches_mib: Vec<usize>,
    redb_caches_mib: Vec<usize>,
    repeats: usize,
    ab_split: bool,
    include_blocks_split: bool,
    test_50ms_age: bool,
    run_cache_sweep: bool,
    run_iso_hlog: bool,
    cleanup_fixtures: bool,
}

fn parse_mode_token(tok: &str) -> Result<SplitMode, String> {
    match tok.trim() {
        "full_redb" => Ok(SplitMode::FullRedb),
        "split_hash" => Ok(SplitMode::SplitHash),
        "split_hash+blks" | "split_hash_and_blocks" => Ok(SplitMode::SplitHashAndBlocks),
        other => Err(format!(
            "unknown mode {other:?}: expected full_redb, split_hash, or split_hash+blks"
        )),
    }
}

fn parse_scale_token(tok: &str) -> Result<(String, usize), String> {
    let t = tok.trim();
    if t.eq_ignore_ascii_case("tip") {
        Ok(("tip_40.4M".to_string(), TIP_TOTAL_LIVE_KEYS))
    } else if let Some(m) = t.strip_suffix('M').or_else(|| t.strip_suffix('m')) {
        let n: usize = m.parse().map_err(|e| format!("bad scale {t}: {e}"))?;
        Ok((format!("{n}M"), n * 1_000_000))
    } else {
        let n: usize = t.parse().map_err(|e| format!("bad scale {t}: {e}"))?;
        let label = if n == 0 {
            "0_clean".to_string()
        } else if n >= 1_000_000 && n.is_multiple_of(1_000_000) {
            format!("{}M", n / 1_000_000)
        } else {
            n.to_string()
        };
        Ok((label, n))
    }
}

fn parse_usize_csv(s: &str) -> Result<Vec<usize>, String> {
    s.split(',')
        .map(|p| {
            p.trim()
                .parse::<usize>()
                .map_err(|e| format!("bad int {p}: {e}"))
        })
        .collect()
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args = CliArgs {
        trace_path: PathBuf::from("test/.scratch/v1-baseline/kv_trace_alphanet.bin"),
        work_dir: PathBuf::from("test/.scratch/p1b-tip-scale"),
        scales: vec![
            ("0_clean".into(), 0),
            ("1M".into(), 1_000_000),
            ("10M".into(), 10_000_000),
            ("tip_40.4M".into(), TIP_TOTAL_LIVE_KEYS),
        ],
        explicit_modes: None,
        batches: vec![256, 1024, 4096],
        max_age_ms: 3_600_000,
        hot_caches_mib: vec![128, 512],
        redb_caches_mib: vec![128, 512],
        repeats: 1,
        ab_split: true,
        include_blocks_split: true,
        test_50ms_age: true,
        run_cache_sweep: true,
        run_iso_hlog: true,
        cleanup_fixtures: true,
    };

    let mut it = env::args().skip(1);
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--trace" => {
                args.trace_path = PathBuf::from(it.next().ok_or("missing --trace value")?);
            }
            "--work-dir" => {
                args.work_dir = PathBuf::from(it.next().ok_or("missing --work-dir value")?);
            }
            "--scales" => {
                let raw = it.next().ok_or("missing --scales value")?;
                args.scales = raw
                    .split(',')
                    .map(parse_scale_token)
                    .collect::<Result<Vec<_>, _>>()?;
            }
            "--modes" => {
                let raw = it.next().ok_or("missing --modes value")?;
                args.explicit_modes = Some(raw.split(',').map(parse_mode_token).collect::<Result<
                    Vec<_>,
                    _,
                >>(
                )?);
            }
            "--batches" => {
                let raw = it.next().ok_or("missing --batches value")?;
                args.batches = parse_usize_csv(&raw)?;
            }
            "--max-age-ms" => {
                let raw = it.next().ok_or("missing --max-age-ms value")?;
                args.max_age_ms = raw
                    .trim()
                    .parse::<u64>()
                    .map_err(|e| format!("bad --max-age-ms {raw}: {e}"))?;
            }
            "--hot-mb" | "--hot-cache-mib" => {
                let raw = it.next().ok_or("missing --hot-mb value")?;
                args.hot_caches_mib = parse_usize_csv(&raw)?;
            }
            "--redb-mb" | "--redb-cache-mib" => {
                let raw = it.next().ok_or("missing --redb-mb value")?;
                args.redb_caches_mib = parse_usize_csv(&raw)?;
            }
            "--repeats" => {
                let raw = it.next().ok_or("missing --repeats value")?;
                args.repeats = raw
                    .trim()
                    .parse::<usize>()
                    .map_err(|e| format!("bad --repeats {raw}: {e}"))?
                    .max(1);
            }
            "--no-ab-split" => args.ab_split = false,
            "--no-blocks-split" => args.include_blocks_split = false,
            "--no-50ms-age" => args.test_50ms_age = false,
            "--no-cache-sweep" => args.run_cache_sweep = false,
            "--no-iso-hlog" => args.run_iso_hlog = false,
            "--keep-fixtures" => args.cleanup_fixtures = false,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(args)
}

fn print_result_row(r: &BenchRunResult) {
    println!(
        "| {:<11} | {:<15} | {:>10} | {:>5} | {:>7} | {:>4} | {:>4} | {:>9.1} | {:>9.1} | {:>9.1} | {:>9.0} | {:>7.2} | {:>7.2} | {:>7.1} | {:>7.1} | {:>6.2} | {:>6.2} | {:>6.2}x | {:>5.1}% | {:>5.1}% | {:>6.0} |",
        r.scale_label,
        r.mode.label(),
        r.preloaded_keys,
        r.batch_size,
        r.max_age_ms,
        r.hot_cache_mib,
        r.redb_cache_mib,
        r.total_mom_s,
        r.early_mom_s,
        r.tip_mom_s,
        r.kv_ops_s,
        r.commit_p50_ms,
        r.commit_p99_ms,
        r.commit_sum_ms,
        r.snap_read_sum_ms,
        r.db_delta_mib,
        r.os_disk_write_mib,
        r.write_amp_disk,
        r.replay_cache_hit_pct,
        r.hot_probe_hit_pct,
        r.hot_probe_ns_per_get,
    );
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args()?;
    fs::create_dir_all(&args.work_dir)?;

    println!("=== Phase 1 Tip-Scale Exit Gate (`B4 + C5`) — zenon-store ===");
    println!("Trace: {}", args.trace_path.display());
    if sample_proc_io().is_some() {
        println!(
            "Telemetry: macOS proc_pid_rusage(RUSAGE_INFO_V4) active (WA_log = pwrite bytes, WA_dsk = physical SSD bytes; ProcPeakRSS = process lifetime max, typically set during bulk preload; CurRSS = post-replay footprint)"
        );
    } else {
        println!(
            "Telemetry: FALLBACK file-size delta only (non-macOS or python3 unavailable; OS physical WA_dsk/DiskR/RSS unavailable)"
        );
    }
    println!(
        "Note: `full_redb` is the implemented P1a/P1b layout; `split_hash` and `split_hash+blks` are MOCK UPPER BOUNDS (unindexed fdatasync append log + zero-cost None lookups)."
    );
    let t_load = Instant::now();
    let dataset = load_trace(&args.trace_path)?;
    println!(
        "Loaded {} records ({} ops, {:.2} MiB patch payload; early 10k: {} ops / {:.2} MiB, tip 10k: {} ops / {:.2} MiB; {} unique addrs, {} hot mutable keys) in {:.2}s",
        dataset.records.len(),
        dataset.early_ops + dataset.tip_ops,
        (dataset.early_logical_bytes + dataset.tip_logical_bytes) as f64 / (MIB as f64),
        dataset.early_ops,
        dataset.early_logical_bytes as f64 / (MIB as f64),
        dataset.tip_ops,
        dataset.tip_logical_bytes as f64 / (MIB as f64),
        dataset.real_addrs.len(),
        dataset.hot_keys.len(),
        t_load.elapsed().as_secs_f64()
    );

    // 1. Isolated HeightLog micro-benchmark.
    if args.run_iso_hlog {
        run_height_log_isolated(&dataset, &args.work_dir, &args.batches)?;
    }

    // 2. Full VersionedStore sweep across scaling ladder + cache matrix + A/B split-index decision.
    let mut results: Vec<BenchRunResult> = Vec::new();
    let mut fixture_dirs: Vec<PathBuf> = Vec::new();

    println!("\n=== VersionedStore Tip-Scale Replay Matrix (20,000 real mainnet momentums) ===");
    println!(
        "| Scale       | Mode            |   PreloadK | Batch |   AgeMs | HotM | RedM | All mom/s | Erl mom/s | Tip mom/s |  kv_ops/s | c_p50ms | c_p99ms | c_summs | rd_smms | db+MiB | dkWMiB |  WA_dsk | RepHit | HotHit | Hot_ns |"
    );
    println!(
        "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"
    );

    let default_hot = *args.hot_caches_mib.last().unwrap_or(&512);
    let default_redb = *args.redb_caches_mib.last().unwrap_or(&256);
    let primary_max_age = Duration::from_millis(args.max_age_ms);

    for (scale_label, target_scale) in &args.scales {
        let modes = if let Some(ref explicit) = args.explicit_modes {
            explicit.clone()
        } else {
            let mut m = vec![SplitMode::FullRedb];
            if args.ab_split && *target_scale >= 1_000_000 {
                m.push(SplitMode::SplitHash);
                if args.include_blocks_split {
                    m.push(SplitMode::SplitHashAndBlocks);
                }
            }
            m
        };

        for mode in modes {
            let plan = PreloadPlan::for_scale(*target_scale, mode);
            let fixture_dir = args
                .work_dir
                .join(format!("fixture_{scale_label}_{}", mode.label()));
            let fixture_db = fixture_dir.join("state.db");
            let preloaded_keys = if fixture_db.exists() {
                let sz = fs::metadata(&fixture_db)?.len();
                eprintln!(
                    "[fixture] reusing {} ({} keys expected, {:.1} MiB)",
                    fixture_dir.display(),
                    plan.expected_keys(),
                    sz as f64 / (MIB as f64)
                );
                plan.expected_keys()
            } else {
                eprintln!(
                    "[fixture] preloading {} ({} expected keys)...",
                    fixture_dir.display(),
                    plan.expected_keys()
                );
                let (inserted, sz, dt) =
                    preload_redb_fixture(&fixture_dir, plan, &dataset.real_addrs)?;
                eprintln!(
                    "[fixture] built {} ({} keys, {:.1} MiB) in {:.2}s ({:.0} keys/s)",
                    fixture_dir.display(),
                    inserted,
                    sz as f64 / (MIB as f64),
                    dt.as_secs_f64(),
                    inserted as f64 / dt.as_secs_f64().max(1e-6)
                );
                inserted
            };
            fixture_dirs.push(fixture_dir.clone());

            // Sweep batch sizes at default caches (with `--repeats` independent trials).
            for &batch in &args.batches {
                for trial in 1..=args.repeats {
                    let lbl = if args.repeats > 1 {
                        format!("{scale_label}_r{trial}")
                    } else {
                        scale_label.clone()
                    };
                    let run_dir = args
                        .work_dir
                        .join(format!("run_{lbl}_{}_b{batch}", mode.label()));
                    let res = run_single_bench(
                        &dataset,
                        &fixture_db,
                        &run_dir,
                        &lbl,
                        preloaded_keys,
                        mode,
                        batch,
                        primary_max_age,
                        default_hot,
                        default_redb,
                    )?;
                    print_result_row(&res);
                    results.push(res);
                }
            }

            // Cache sensitivity sweep (`128 MiB` vs `512 MiB` for HotStateCache & redb_cache) at
            // `batch = 1024` for FullRedb at tip (and 10M) and SplitHash at tip.
            let run_cache_sweep = args.run_cache_sweep
                && *target_scale >= 10_000_000
                && (mode == SplitMode::FullRedb || mode == SplitMode::SplitHash);
            if run_cache_sweep {
                let probe_batch = if args.batches.contains(&1024) {
                    1024
                } else {
                    args.batches[0]
                };
                for &hc in &args.hot_caches_mib {
                    for &rc in &args.redb_caches_mib {
                        if hc == default_hot && rc == default_redb {
                            continue;
                        }
                        let run_dir = args.work_dir.join(format!(
                            "run_{scale_label}_{}_b{probe_batch}_h{hc}_r{rc}",
                            mode.label()
                        ));
                        let res = run_single_bench(
                            &dataset,
                            &fixture_db,
                            &run_dir,
                            scale_label,
                            preloaded_keys,
                            mode,
                            probe_batch,
                            primary_max_age,
                            hc,
                            rc,
                        )?;
                        print_result_row(&res);
                        results.push(res);
                    }
                }
            }

            // Check `max_age = 50 ms` interaction at `batch = 4096` on tip scale.
            if args.test_50ms_age
                && *target_scale == TIP_TOTAL_LIVE_KEYS
                && (mode == SplitMode::FullRedb || mode == SplitMode::SplitHash)
            {
                let run_dir = args
                    .work_dir
                    .join(format!("run_{scale_label}_{}_b4096_age50ms", mode.label()));
                let res = run_single_bench(
                    &dataset,
                    &fixture_db,
                    &run_dir,
                    &format!("{scale_label}_50m"),
                    preloaded_keys,
                    mode,
                    4096,
                    Duration::from_millis(50),
                    default_hot,
                    default_redb,
                )?;
                print_result_row(&res);
                results.push(res);
            }
        }
    }

    // Detailed telemetry summary (write amplification, diverted sync, cur/peak RSS, commit counts).
    println!("\n=== Detailed Telemetry Breakdown ===");
    println!(
        "| Scale | Mode | Batch | AgeMs | HotM/RedM | Commits | c_max_ms | div_sync_ms | HashRds | OthRds | InitMiB | HistMiB | DivMiB | LogW_MiB | WA_log | DiskR_MiB | CurRSS_MiB | ProcPeakRSS_MiB | Telemetry |"
    );
    println!(
        "|---|---|---:|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|"
    );
    for r in &results {
        println!(
            "| {} | {} | {} | {} | {}/{} | {} | {:.2} | {:.2} | {} | {} | {:.1} | {:.2} | {:.2} | {:.2} | {:.2}x | {:.2} | {:.1} | {:.1} | {} |",
            r.scale_label,
            r.mode.label(),
            r.batch_size,
            r.max_age_ms,
            r.hot_cache_mib,
            r.redb_cache_mib,
            r.commits,
            r.commit_max_ms,
            r.diverted_sync_sum_ms,
            r.snap_reads_hash,
            r.snap_reads_other,
            r.db_initial_mib,
            r.history_mib,
            r.diverted_mib,
            r.os_logical_write_mib,
            r.write_amp_logical,
            r.os_disk_read_mib,
            r.cur_rss_mib,
            r.peak_rss_mib,
            if r.used_proc_rusage {
                "proc_rusage"
            } else {
                "file_delta_fallback"
            },
        );
    }

    if args.cleanup_fixtures {
        for dir in fixture_dirs {
            if dir.exists() {
                let _ = fs::remove_dir_all(&dir);
            }
        }
        eprintln!(
            "[cleanup] removed temporary preloaded fixtures under {}",
            args.work_dir.display()
        );
    }

    Ok(())
}
