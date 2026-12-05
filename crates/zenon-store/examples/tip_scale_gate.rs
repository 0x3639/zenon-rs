//! Phase 1 Mandatory Tip-Scale Exit Gate (`B4 + C5`) for `zenon-store`.
//!
//! Benchmarks the **real, fully integrated [`VersionedStore`]** (`RedbEngine` + `HeightLog` +
//! on-disk [`WriteOnceStore`] + `HotStateCache` + Stage-5 double-buffered flusher), opened via
//! [`VersionedStore::from_parts_in_dir`], replaying real mainnet `0x66` `Patch.Dump()` records
//! from `test/.scratch/v1-baseline/kv_trace_alphanet.bin` (`100,001..=110,000` early populated era
//! and `14,496,514..=14,506,513` tip era, optionally extended across `--passes <n>` salted passes
//! such as `60,000` momentums to exercise multi-level universal compaction at locked `batch = 4096`):
//! - Key-cardinality scaling ladder (`0`, `1M`, `10M`, full mainnet tip `40.42M` live `NomState`
//!   keys partitioned strictly by [`is_write_once_key`]: `8.99M` mutable/contract keys in `redb` +
//!   `31.43M` write-once keys in `WriteOnceStore` with 14-bit/key `k = 10` Bloom filters and
//!   bounded universal size-tiered compaction capped at `WRITE_ONCE_MAX_RUNS = 12`)
//! - Worst-case `MAX_RUNS = 12` preload layouts (`--wo-layout tiered12 | equal12 | equal4`):
//!   - `tiered12`: realistic quiescent 12-run tip layout (`[1×T8, 2×T7, 3×T6, 3×T5, 2×T4, 1×T3]`
//!     = `31.43M` keys; Commit #1 fires `MAX_RUNS = 12` hard-cap merge, Commit #2 fires full
//!     3-level `T4 -> T5 -> T6 -> T7` cascade, remaining commits trigger repeated `T4 -> T5` merges)
//!   - `equal12`: pessimistic `12 × 2.62M` equal cold `T7` runs (`31.43M` keys)
//!   - `equal4`: `4 × 7.86M` equal cold `T7` runs (`31.43M` keys)
//! - Mandatory real point-lookup workload via [`FrontierView::get`] across the `31.43M`-key
//!   on-disk `WriteOnceStore` (`100,000` random positive cold-NVMe hits + `100,000` random
//!   negative misses with exact empirical per-run & aggregate 14-bit Bloom false-positive rates)
//! - Memory & I/O telemetry: exact `WriteOnceStore` `(bloom_MiB, index_MiB)`, `WA_log` / `WA_dsk`
//!   (including all compaction bytes written), `DiskR`, `RepHit`, `HotHit`, `OpenRSS`, `CurRSS`,
//!   `ProcPeakRSS`, plus strict per-column median summary across repeats (`N29`).
//!
//! **CLI flags:**
//! - `--trace <path>` (default `test/.scratch/v1-baseline/kv_trace_alphanet.bin`)
//! - `--work-dir <path>` (default `test/.scratch/p1c-tip-scale`)
//! - `--scales <csv>` (default `0,1000000,10000000,tip`)
//! - `--wo-layout <tiered12|equal12|equal4>` (default `tiered12`)
//! - `--passes <n>` (default `1`; `3` replays `60,000` momentums with unique salted WO keys)
//! - `--batches <csv>` (default `1024,4096`)
//! - `--max-age-ms <ms>` (default `250`)
//! - `--hot-mb <csv>` / `--hot-cache-mib <csv>` (default `512`)
//! - `--redb-mb <csv>` / `--redb-cache-mib <csv>` (default `256`)
//! - `--repeats <n>` (default `3`; run `n` independent trials per configuration)
//! - `--lookup-count <n>` (default `100000` positive + `100000` negative lookups; `0` disables)
//! - `--pre-lookup` (also run the point-lookup probe BEFORE replay on initial cold runs)
//! - `--lookup-all-scales` (run the point-lookup probe on every non-empty scale, not just `tip`)
//! - `--iso-wo` / `--no-iso-wo` (default enabled: isolated `WriteOnceStore` compaction micro-probe)
//! - `--iso-hlog` / `--no-iso-hlog` (default disabled: isolated `HeightLog` append probe)
//! - `--cache-sweep` (default disabled: sweep every `(hot_mb, redb_mb)` pair at `10M`/`tip`)
//! - `--keep-fixtures` (retain preloaded fixtures on disk for subsequent isolated-RSS invocations)
//!
//! Example (worst-case 12-run tip-scale with 60,000-momentum cascading compaction & 3 repeats):
//! ```sh
//! CARGO_TARGET_DIR=test/.scratch/p1c-tip-scale/target \
//!   cargo run --locked --release -p zenon-store --example tip_scale_gate -- \
//!     --scales tip --wo-layout tiered12 --passes 3 --batches 4096 \
//!     --max-age-ms 250 --hot-mb 512 --redb-mb 256 --repeats 3 --lookup-count 100000
//! ```

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use redb::{Builder, Database, Durability, TableDefinition};
use zenon_common::types::{deserialize_hash_height, Hash, HashHeight};
use zenon_store::{
    is_write_once_key, size_tier, FlushPolicy, HeightLog, HeightLogConfig, HotStateCache, KvIter,
    MomentumCommitInput, Patch, RedbEngine, StateBackend, StateSnapshot, StoreConfig, StoreError,
    TableId, TableWrite, VersionedStore, WriteBatch, WriteOnceManifest, WriteOnceStore,
    COMMIT_TX_ID_KEY, DEFAULT_FLUSH_MAX_STAGED_BYTES, WO_MANIFEST_META_KEY,
    WRITE_ONCE_BLOOM_BITS_PER_KEY, WRITE_ONCE_BLOOM_K, WRITE_ONCE_DIR_NAME, WRITE_ONCE_MAX_RUNS,
};

const TRACE_MAGIC: &[u8; 8] = b"ZNKV0001";
const EARLY_WINDOW_LEN: usize = 10_000;
const MIB: usize = 1024 * 1024;
const MAINNET_TIP_HEIGHT: u64 = 14_506_513;

// Exact live NomState cardinalities at mainnet h = 14,506,513 (`kv_stats_mainnet.json`,
// excluding `[0x02]` momentum bodies routed to HeightLog and ~97.8% dead EnableDeleteDb tombstones
// in `0x04||0x05`).
const TIP_ACCOUNTS: usize = 22_319;
const TIP_MOM_HEIGHT_BY_HASH: usize = 14_506_513; // 0x01 (33B -> 8B)  write-once random-hash
const TIP_ACCT_HEIGHT_BY_HASH: usize = 3_291_991; // 0x03||0x01 (54B -> 8B)  write-once random-hash
const TIP_ACCT_BLOCK_BY_HEIGHT: usize = 3_291_991; // 0x03||0x02 (30B -> 441B) write-once per-acct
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
    trace_wo_keys: Vec<Vec<u8>>,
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
    let mut trace_wo_keys: Vec<Vec<u8>> = Vec::with_capacity(64_000);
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
                    trace_wo_keys.push(k.to_vec());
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
                    if opt_v.is_some() && is_write_once_key(k) {
                        trace_wo_keys.push(k.to_vec());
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
        trace_wo_keys,
        early_logical_bytes,
        tip_logical_bytes,
        early_ops,
        tip_ops,
    })
}

// ---------------------------------------------------------------------------
// Deterministic Partitioned Bulk Preloader (`redb` mutable + `WriteOnceStore` L3)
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
/// `idx in 0..total`, ensuring real random SHA3-256 hashes span the full keyspace uniformly.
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

#[inline]
fn bucket_share(total: usize, idx: usize, buckets: usize) -> usize {
    if buckets == 0 {
        return 0;
    }
    let base = total / buckets;
    let rem = total % buckets;
    base + usize::from(idx < rem)
}

/// Exact `O(1)` inverse of [`bucket_share`]: maps global item offset `u in 0..total` to
/// `(bucket_idx, local_idx)`.
#[inline]
fn unbucket(u: usize, total: usize, buckets: usize) -> (usize, usize) {
    let base = total / buckets;
    let rem = total % buckets;
    let split = rem * (base + 1);
    if u < split {
        (u / (base + 1), u % (base + 1))
    } else {
        let off = u - split;
        (rem + off / base, off % base)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WoPreloadLayout {
    /// Realistic quiescent `MAX_RUNS = 12` tiered layout (`[1×T8, 2×T7, 3×T6, 3×T5, 2×T4, 1×T3]`
    /// oldest-to-newest): exercises both `MAX_RUNS = 12` hard-cap merge and 3-level `T4->T7`
    /// cascade without collapsing the `T8` base run.
    Tiered12,
    /// Pessimistic `12` equal-sized cold `T7` runs (`~2.62M` keys each at tip).
    Equal12,
    /// `4` equal-sized cold `T7` runs (`~7.86M` keys each at tip).
    Equal4,
}

impl WoPreloadLayout {
    const fn label(self) -> &'static str {
        match self {
            Self::Tiered12 => "tiered12",
            Self::Equal12 => "equal12",
            Self::Equal4 => "equal4",
        }
    }

    /// Returns oldest-to-newest `(lo, hi, period)` modulo residue slices partitioning `[0, period)`.
    fn slices(self) -> Vec<ShardSlice> {
        let weights: &[usize] = match self {
            // Sum = 19,643 -> at 31,428,756 WO keys (~1,600 keys/unit):
            // 1×17.60M (T8), 2×5.20M (T7), 3×1.01M (T6), 3×121.6K (T5), 2×19.2K (T4), 1×1.6K (T3).
            Self::Tiered12 => &[11_000, 3_250, 3_250, 630, 630, 630, 76, 76, 76, 12, 12, 1],
            Self::Equal12 => &[1; 12],
            Self::Equal4 => &[1; 4],
        };
        let period: usize = weights.iter().sum();
        let mut out = Vec::with_capacity(weights.len());
        let mut lo = 0usize;
        for &w in weights {
            let hi = lo + w;
            out.push(ShardSlice { lo, hi, period });
            lo = hi;
        }
        out
    }
}

#[derive(Clone, Copy, Debug)]
struct ShardSlice {
    lo: usize,
    hi: usize,
    period: usize,
}

impl ShardSlice {
    /// Exact count of indices `i in 0..total` satisfying `lo <= (i % period) < hi`.
    #[inline]
    fn count(self, total: usize) -> usize {
        let full = total / self.period;
        let rem = total % self.period;
        let partial = rem.saturating_sub(self.lo).min(self.hi - self.lo);
        full * (self.hi - self.lo) + partial
    }

    #[inline]
    fn first(self) -> usize {
        self.lo
    }

    #[inline]
    fn advance(self, i: usize) -> usize {
        let r = i % self.period;
        if r + 1 < self.hi {
            i + 1
        } else {
            (i - r) + self.period + self.lo
        }
    }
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
    // Write-once prefixes (routed to WriteOnceStore L3 runs):
    mom_height_by_hash: usize,   // 0x01
    acct_height_by_hash: usize,  // 0x03||addr||0x01
    acct_block_by_height: usize, // 0x03||addr||0x02
    recv_marker: usize,          // 0x03||addr||0x06
    mb_perm_unrecv: usize,       // 0x04||addr||0x04
    mb_block_recv: usize,        // 0x04||addr||0x06
    blk_confirm_height: usize,   // 0x05
    acct_header_by_hash: usize,  // 0x09
    // Mutable / contract / sequencer prefixes (routed to redb):
    accounts: usize,         // 0x03||addr||0x00 and 0x08||addr
    acct_balance: usize,     // 0x03||addr||0x03
    contract_storage: usize, // 0x03||addr||0x04
    chain_plasma: usize,     // 0x03||addr||0x05
    mb_pending_live: usize,  // 0x04||addr||0x05
    mb_seq_header: usize,    // 0x04||addr||0x08
}

impl PreloadPlan {
    fn for_scale(target_scale: usize) -> Self {
        if target_scale == 0 {
            return Self {
                target_scale: 0,
                mom_height_by_hash: 0,
                acct_height_by_hash: 0,
                acct_block_by_height: 0,
                recv_marker: 0,
                mb_perm_unrecv: 0,
                mb_block_recv: 0,
                blk_confirm_height: 0,
                acct_header_by_hash: 0,
                accounts: 0,
                acct_balance: 0,
                contract_storage: 0,
                chain_plasma: 0,
                mb_pending_live: 0,
                mb_seq_header: 0,
            };
        }
        let num = target_scale.min(TIP_TOTAL_LIVE_KEYS);
        let den = TIP_TOTAL_LIVE_KEYS;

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
            mom_height_by_hash: scale_count(TIP_MOM_HEIGHT_BY_HASH, num, den, 1),
            acct_height_by_hash: scale_count(TIP_ACCT_HEIGHT_BY_HASH, num, den, 1),
            acct_block_by_height: scale_count(TIP_ACCT_BLOCK_BY_HEIGHT, num, den, 1),
            recv_marker: scale_count(TIP_RECV_MARKER, num, den, 1),
            mb_perm_unrecv: scale_count(TIP_MB_PERM_UNRECV, num, den, 1),
            mb_block_recv: scale_count(TIP_MB_BLOCK_RECV, num, den, 1),
            blk_confirm_height: scale_count(TIP_BLK_CONFIRM_HEIGHT, num, den, 1),
            acct_header_by_hash: scale_count(TIP_ACCT_HEADER_BY_HASH, num, den, 1),
            accounts,
            acct_balance,
            contract_storage: scale_count(TIP_CONTRACT_STORAGE, num, den, 1),
            chain_plasma,
            mb_pending_live: scale_count(TIP_MB_PENDING_LIVE, num, den, 1),
            mb_seq_header: scale_count(TIP_MB_SEQ_HEADER, num, den, 1),
        }
    }

    fn expected_wo_keys(self) -> usize {
        if self.target_scale == 0 {
            return 0;
        }
        self.mom_height_by_hash
            + self.acct_height_by_hash
            + self.acct_block_by_height
            + self.recv_marker
            + self.mb_perm_unrecv
            + self.mb_block_recv
            + self.blk_confirm_height
            + self.acct_header_by_hash
    }

    fn expected_redb_keys(self) -> usize {
        if self.target_scale == 0 {
            return 0;
        }
        self.accounts // 0x03||0x00
            + self.acct_balance
            + self.contract_storage
            + self.chain_plasma
            + 11 // 0x03||0x07
            + self.mb_pending_live
            + 11 // 0x04||0x07
            + self.mb_seq_header
            + self.accounts // 0x08
    }

    fn expected_total_keys(self) -> usize {
        self.expected_redb_keys() + self.expected_wo_keys()
    }
}

/// Builds a strictly sorted address table of length `count` that includes all real addresses seen
/// in `kv_trace_alphanet.bin` plus synthetic uniformly distributed addresses.
fn build_sorted_accounts(real_addrs: &[[u8; 20]], target_count: usize) -> Vec<[u8; 20]> {
    let mut set: BTreeSet<[u8; 20]> = BTreeSet::new();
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
        a[0] = 0x00;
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

/// Streaming constant-RAM iterator yielding one run's write-once `(key, val)` pairs in
/// strictly ascending lexicographical order across all 8 write-once prefixes, with an exact
/// [`ExactSizeIterator`] `size_hint()` so [`WriteOnceStore::bulk_preload_sorted_run`] builds the
/// run and its 14-bit/key Bloom filter in a single pass.
struct WriteOnceShardIter<'a> {
    plan: PreloadPlan,
    accounts: &'a [[u8; 20]],
    slice: ShardSlice,
    remaining: usize,
    // State machine:
    //   0 => 0x01 || hash[32]
    //   1 => 0x03 || addr[20] || sub ({0x01, 0x02, 0x06})
    //   2 => 0x04 || addr[20] || sub ({0x04, 0x06})
    //   3 => 0x05 || hash[32]
    //   4 => 0x09 || hash[32]
    //   5 => done
    stage: u8,
    ai: usize,
    sub: u8,
    idx: usize,
    val_8: [u8; 8],
    val_66: [u8; 66],
    val_441: [u8; 441],
}

impl<'a> WriteOnceShardIter<'a> {
    fn new(plan: PreloadPlan, accounts: &'a [[u8; 20]], slice: ShardSlice) -> Self {
        let n_acct = accounts.len();
        let mut total = slice.count(plan.mom_height_by_hash)
            + slice.count(plan.blk_confirm_height)
            + slice.count(plan.acct_header_by_hash);
        for ai in 0..n_acct {
            total += slice.count(bucket_share(plan.acct_height_by_hash, ai, n_acct));
            total += slice.count(bucket_share(plan.acct_block_by_height, ai, n_acct));
            total += slice.count(bucket_share(plan.recv_marker, ai, n_acct));
            total += slice.count(bucket_share(plan.mb_perm_unrecv, ai, n_acct));
            total += slice.count(bucket_share(plan.mb_block_recv, ai, n_acct));
        }

        let mut val_8 = [0u8; 8];
        let mut val_66 = [0u8; 66];
        let mut val_441 = [0u8; 441];
        fill_pseudo(&mut val_8, 101);
        fill_pseudo(&mut val_66, 105);
        fill_pseudo(&mut val_441, 106);

        Self {
            plan,
            accounts,
            slice,
            remaining: total,
            stage: 0,
            ai: 0,
            sub: 0,
            idx: slice.first(),
            val_8,
            val_66,
            val_441,
        }
    }
}

impl Iterator for WriteOnceShardIter<'_> {
    type Item = (Vec<u8>, Vec<u8>);

    fn next(&mut self) -> Option<Self::Item> {
        let n_acct = self.accounts.len();
        loop {
            match self.stage {
                0 => {
                    if self.idx < self.plan.mom_height_by_hash {
                        let i = self.idx;
                        self.idx = self.slice.advance(i);
                        self.remaining -= 1;
                        let mut k = vec![0u8; 33];
                        k[0] = 0x01;
                        let mut h32 = [0u8; 32];
                        fill_monotonic_hash32(
                            &mut h32,
                            i,
                            self.plan.mom_height_by_hash,
                            0x0101_0101,
                        );
                        k[1..33].copy_from_slice(&h32);
                        let v = ((i as u64) + 1).to_be_bytes().to_vec();
                        return Some((k, v));
                    }
                    self.stage = 1;
                    self.ai = 0;
                    self.sub = 0;
                    self.idx = self.slice.first();
                }
                1 => {
                    if self.ai >= n_acct {
                        self.stage = 2;
                        self.ai = 0;
                        self.sub = 0;
                        self.idx = self.slice.first();
                        continue;
                    }
                    let addr = &self.accounts[self.ai];
                    match self.sub {
                        0 => {
                            let n_01 = bucket_share(self.plan.acct_height_by_hash, self.ai, n_acct);
                            if self.idx < n_01 {
                                let j = self.idx;
                                self.idx = self.slice.advance(j);
                                self.remaining -= 1;
                                let mut k = vec![0u8; 54];
                                k[0] = 0x03;
                                k[1..21].copy_from_slice(addr);
                                k[21] = 0x01;
                                let mut h32 = [0u8; 32];
                                fill_monotonic_hash32(
                                    &mut h32,
                                    j,
                                    n_01,
                                    0x0301_0000 ^ (self.ai as u64),
                                );
                                k[22..54].copy_from_slice(&h32);
                                return Some((k, self.val_8.to_vec()));
                            }
                            self.sub = 1;
                            self.idx = self.slice.first();
                        }
                        1 => {
                            let n_02 =
                                bucket_share(self.plan.acct_block_by_height, self.ai, n_acct);
                            if self.idx < n_02 {
                                let j = self.idx;
                                self.idx = self.slice.advance(j);
                                self.remaining -= 1;
                                let mut k = vec![0u8; 30];
                                k[0] = 0x03;
                                k[1..21].copy_from_slice(addr);
                                k[21] = 0x02;
                                k[22..30].copy_from_slice(&((j as u64) + 1).to_be_bytes());
                                return Some((k, self.val_441.to_vec()));
                            }
                            self.sub = 2;
                            self.idx = self.slice.first();
                        }
                        _ => {
                            let n_06 = bucket_share(self.plan.recv_marker, self.ai, n_acct);
                            if self.idx < n_06 {
                                let j = self.idx;
                                self.idx = self.slice.advance(j);
                                self.remaining -= 1;
                                let mut k = vec![0u8; 54];
                                k[0] = 0x03;
                                k[1..21].copy_from_slice(addr);
                                k[21] = 0x06;
                                let mut h32 = [0u8; 32];
                                fill_monotonic_hash32(
                                    &mut h32,
                                    j,
                                    n_06,
                                    0x0306_0000 ^ (self.ai as u64),
                                );
                                k[22..54].copy_from_slice(&h32);
                                return Some((k, self.val_8.to_vec()));
                            }
                            self.ai += 1;
                            self.sub = 0;
                            self.idx = self.slice.first();
                        }
                    }
                }
                2 => {
                    if self.ai >= n_acct {
                        self.stage = 3;
                        self.idx = self.slice.first();
                        continue;
                    }
                    let addr = &self.accounts[self.ai];
                    if self.sub == 0 {
                        let n_04 = bucket_share(self.plan.mb_perm_unrecv, self.ai, n_acct);
                        if self.idx < n_04 {
                            let j = self.idx;
                            self.idx = self.slice.advance(j);
                            self.remaining -= 1;
                            let mut k = vec![0u8; 54];
                            k[0] = 0x04;
                            k[1..21].copy_from_slice(addr);
                            k[21] = 0x04;
                            let mut h32 = [0u8; 32];
                            fill_monotonic_hash32(
                                &mut h32,
                                j,
                                n_04,
                                0x0404_0000 ^ (self.ai as u64),
                            );
                            k[22..54].copy_from_slice(&h32);
                            return Some((k, self.val_8.to_vec()));
                        }
                        self.sub = 1;
                        self.idx = self.slice.first();
                    } else {
                        let n_06 = bucket_share(self.plan.mb_block_recv, self.ai, n_acct);
                        if self.idx < n_06 {
                            let j = self.idx;
                            self.idx = self.slice.advance(j);
                            self.remaining -= 1;
                            let mut k = vec![0u8; 54];
                            k[0] = 0x04;
                            k[1..21].copy_from_slice(addr);
                            k[21] = 0x06;
                            let mut h32 = [0u8; 32];
                            fill_monotonic_hash32(
                                &mut h32,
                                j,
                                n_06,
                                0x0406_0000 ^ (self.ai as u64),
                            );
                            k[22..54].copy_from_slice(&h32);
                            return Some((k, self.val_66.to_vec()));
                        }
                        self.ai += 1;
                        self.sub = 0;
                        self.idx = self.slice.first();
                    }
                }
                3 => {
                    if self.idx < self.plan.blk_confirm_height {
                        let i = self.idx;
                        self.idx = self.slice.advance(i);
                        self.remaining -= 1;
                        let mut k = vec![0u8; 33];
                        k[0] = 0x05;
                        let mut h32 = [0u8; 32];
                        fill_monotonic_hash32(
                            &mut h32,
                            i,
                            self.plan.blk_confirm_height,
                            0x0505_0505,
                        );
                        k[1..33].copy_from_slice(&h32);
                        return Some((k, self.val_8.to_vec()));
                    }
                    self.stage = 4;
                    self.idx = self.slice.first();
                }
                4 => {
                    if self.idx < self.plan.acct_header_by_hash {
                        let i = self.idx;
                        self.idx = self.slice.advance(i);
                        self.remaining -= 1;
                        let mut k = vec![0u8; 33];
                        k[0] = 0x09;
                        let mut h32 = [0u8; 32];
                        fill_monotonic_hash32(
                            &mut h32,
                            i,
                            self.plan.acct_header_by_hash,
                            0x0909_0909,
                        );
                        k[1..33].copy_from_slice(&h32);
                        return Some((k, self.val_66.to_vec()));
                    }
                    self.stage = 5;
                }
                _ => return None,
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for WriteOnceShardIter<'_> {}

struct PreloadSummary {
    redb_keys: usize,
    wo_keys: usize,
    wo_runs: usize,
    wo_tiers: String,
    redb_bytes: u64,
    wo_bytes: u64,
    elapsed: Duration,
}

fn format_tier_summary(manifest: &WriteOnceManifest) -> String {
    let mut counts: BTreeMap<u8, usize> = BTreeMap::new();
    for r in &manifest.runs {
        *counts.entry(r.level).or_insert(0) += 1;
    }
    if counts.is_empty() {
        return "none".to_string();
    }
    counts
        .into_iter()
        .map(|(tier, n)| format!("T{tier}x{n}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Preloads a real partitioned fixture under `fixture_dir`:
/// - `WriteOnceStore`: all 8 write-once prefixes across `layout` streaming runs
///   (`fixture_dir/write_once/run_NNNNNN.dat`),
/// - `redb` (`fixture_dir/state.db`): all remaining mutable/contract/sequencer `NomState` keys
///   plus `NomMeta[COMMIT_TX_ID_KEY] = 1` and `NomMeta[WO_MANIFEST_META_KEY] = manifest_bytes`.
fn preload_partitioned_fixture(
    fixture_dir: &Path,
    plan: PreloadPlan,
    accounts: &[[u8; 20]],
    layout: WoPreloadLayout,
) -> Result<PreloadSummary, Box<dyn std::error::Error>> {
    if fixture_dir.exists() {
        fs::remove_dir_all(fixture_dir)?;
    }
    fs::create_dir_all(fixture_dir)?;

    let t0 = Instant::now();

    // 1. Preload WriteOnceStore runs oldest-to-newest (streaming single-pass 14-bit Bloom).
    let mut wo_keys = 0usize;
    let mut wo_runs = 0usize;
    let mut wo_tiers = "none".to_string();
    let mut wo_manifest_bytes: Option<Vec<u8>> = None;

    if plan.expected_wo_keys() > 0 {
        let wo = WriteOnceStore::open(Some(fixture_dir), None)?;
        let slices = if plan.expected_wo_keys() >= 100_000 {
            layout.slices()
        } else {
            vec![ShardSlice {
                lo: 0,
                hi: 1,
                period: 1,
            }]
        };
        let n_slices = slices.len();
        let mut h_cursor = 1u64;
        for (idx, slice) in slices.into_iter().enumerate() {
            let iter = WriteOnceShardIter::new(plan, accounts, slice);
            let expected = iter.len();
            if expected == 0 {
                continue;
            }
            let span = (((expected as u128) * u128::from(MAINNET_TIP_HEIGHT))
                / (plan.expected_wo_keys() as u128))
                .max(1) as u64;
            let min_h = h_cursor;
            let max_h = if idx + 1 == n_slices {
                MAINNET_TIP_HEIGHT
            } else {
                (h_cursor + span - 1).min(MAINNET_TIP_HEIGHT)
            };
            h_cursor = (max_h + 1).min(MAINNET_TIP_HEIGHT);
            let tier = size_tier(expected as u64);
            let manifest_bytes = wo.bulk_preload_sorted_run(tier, min_h, max_h, iter)?;
            wo_keys += expected;
            wo_runs += 1;
            wo_manifest_bytes = Some(manifest_bytes);
        }
        assert_eq!(wo.run_count(), wo_runs);
        assert!(wo.run_count() <= WRITE_ONCE_MAX_RUNS);
        assert_eq!(wo.snapshot().entry_count_estimate(), wo_keys as u64);
        wo_tiers = format_tier_summary(&wo.manifest());
        drop(wo);
    }

    // 2. Preload mutable/contract/sequencer keys into redb (`state.db`).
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
        if let Some(ref mb) = wo_manifest_bytes {
            meta.insert(WO_MANIFEST_META_KEY, mb.as_slice())?;
        }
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
        return Ok(PreloadSummary {
            redb_keys: 0,
            wo_keys: 0,
            wo_runs: 0,
            wo_tiers: "none".to_string(),
            redb_bytes: sz,
            wo_bytes: 0,
            elapsed: t0.elapsed(),
        });
    }

    let embedded_indices: Vec<usize> = accounts
        .iter()
        .enumerate()
        .filter(|(_, a)| a[0] == 0x01)
        .map(|(i, _)| i)
        .take(11)
        .collect();
    let emb_count = embedded_indices.len().max(1);
    let mut emb_rank_of = vec![None; accounts.len()];
    for (rank, &ai) in embedded_indices.iter().enumerate() {
        emb_rank_of[ai] = Some(rank);
    }

    let mut val_8 = [0u8; 8];
    let mut val_32 = [0u8; 32];
    let mut val_38 = [0u8; 38];
    let mut val_65 = [0u8; 65];
    let mut val_66 = [0u8; 66];
    fill_pseudo(&mut val_8, 101);
    fill_pseudo(&mut val_32, 102);
    fill_pseudo(&mut val_38, 103);
    fill_pseudo(&mut val_65, 104);
    fill_pseudo(&mut val_66, 105);

    const CHUNK_KEYS: usize = 2_000_000;
    let mut redb_keys = 0usize;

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

    // Prefix 0x03 non-write-once sub-prefixes: 0x00, 0x03, 0x04, 0x05, 0x07.
    {
        let n_acct = accounts.len();
        let mut ai = 0usize;
        while ai < n_acct {
            let start_ai = ai;
            let mut approx = 0usize;
            while ai < n_acct && (approx == 0 || approx < CHUNK_KEYS) {
                approx += 1
                    + bucket_share(plan.acct_balance, ai, n_acct)
                    + emb_rank_of[ai].map_or(0, |er| {
                        bucket_share(plan.contract_storage, er, emb_count) + 1
                    })
                    + usize::from(ai < plan.chain_plasma);
                ai += 1;
            }
            let end_ai = ai;
            redb_keys += run_tx(&mut |table| {
                let mut n = 0usize;
                let mut k22 = [0u8; 22];
                let mut k32 = [0u8; 32];
                let mut k51 = [0u8; 51];
                k22[0] = 0x03;
                k32[0] = 0x03;
                k51[0] = 0x03;
                let mut h32 = [0u8; 32];

                for (offset, addr) in accounts[start_ai..end_ai].iter().enumerate() {
                    let cur_ai = start_ai + offset;
                    let this_emb_rank = emb_rank_of[cur_ai];

                    // 0x03 || addr || 0x00 (account frontier, 22B -> 38B)
                    k22[1..21].copy_from_slice(addr);
                    k22[21] = 0x00;
                    debug_assert!(!is_write_once_key(&k22));
                    table.insert(k22.as_slice(), val_38.as_slice())?;
                    n += 1;

                    // 0x03 || addr || 0x03 || zts[10] (balances, 32B -> 32B)
                    let n_03 = bucket_share(plan.acct_balance, cur_ai, n_acct);
                    if n_03 > 0 {
                        k32[1..21].copy_from_slice(addr);
                        k32[21] = 0x03;
                        debug_assert!(!is_write_once_key(&k32));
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
                        debug_assert!(!is_write_once_key(&k51));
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
                        debug_assert!(!is_write_once_key(&k22));
                        table.insert(k22.as_slice(), val_32.as_slice())?;
                        n += 1;
                    }

                    // 0x03 || addr || 0x07 (sequencer lastReceived, 22B -> 8B)
                    if this_emb_rank.is_some() {
                        k22[1..21].copy_from_slice(addr);
                        k22[21] = 0x07;
                        debug_assert!(!is_write_once_key(&k22));
                        table.insert(k22.as_slice(), val_8.as_slice())?;
                        n += 1;
                    }
                }
                Ok(n)
            })?;
        }
    }

    // Prefix 0x04 non-write-once sub-prefixes: 0x05, 0x07, 0x08.
    {
        let n_acct = accounts.len();
        let mut ai = 0usize;
        while ai < n_acct {
            let start_ai = ai;
            let mut approx = 0usize;
            while ai < n_acct && (approx == 0 || approx < CHUNK_KEYS) {
                approx += bucket_share(plan.mb_pending_live, ai, n_acct)
                    + emb_rank_of[ai]
                        .map_or(0, |er| bucket_share(plan.mb_seq_header, er, emb_count) + 1);
                ai += 1;
            }
            let end_ai = ai;
            redb_keys += run_tx(&mut |table| {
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

                    // 0x04 || addr || 0x05 || hash[32] (live pending sends, 54B -> 8B)
                    let n_05 = bucket_share(plan.mb_pending_live, cur_ai, n_acct);
                    if n_05 > 0 {
                        k54[1..21].copy_from_slice(addr);
                        k54[21] = 0x05;
                        debug_assert!(!is_write_once_key(&k54));
                        for j in 0..n_05 {
                            fill_monotonic_hash32(&mut h32, j, n_05, 0x0405_0000 ^ (cur_ai as u64));
                            k54[22..54].copy_from_slice(&h32);
                            table.insert(k54.as_slice(), val_8.as_slice())?;
                            n += 1;
                        }
                    }

                    // 0x04 || addr || 0x07 (sequencer numInserted, 22B -> 8B)
                    if this_emb_rank.is_some() {
                        k22[1..21].copy_from_slice(addr);
                        k22[21] = 0x07;
                        debug_assert!(!is_write_once_key(&k22));
                        table.insert(k22.as_slice(), val_8.as_slice())?;
                        n += 1;
                    }

                    // 0x04 || addr || 0x08 || be_u64(h) (sequencer header by height, 30B -> 65B)
                    if let Some(er) = this_emb_rank {
                        let n_08 = bucket_share(plan.mb_seq_header, er, emb_count);
                        k30[1..21].copy_from_slice(addr);
                        k30[21] = 0x08;
                        debug_assert!(!is_write_once_key(&k30));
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

    // Prefix 0x08 || addr[20] (ZNN balance mirror, 21B -> 32B).
    redb_keys += run_tx(&mut |table| {
        let mut k = [0u8; 21];
        k[0] = 0x08;
        debug_assert!(!is_write_once_key(&k));
        for addr in accounts {
            k[1..21].copy_from_slice(addr);
            table.insert(k.as_slice(), val_32.as_slice())?;
        }
        Ok(accounts.len())
    })?;

    // Final durable commit so fixture is clean on disk.
    let mut final_tx = db.begin_write()?;
    final_tx.set_durability(Durability::Immediate)?;
    final_tx.commit()?;
    drop(db);

    let redb_bytes = fs::metadata(&db_path)?.len();
    let wo_bytes = dir_total_bytes(&fixture_dir.join(WRITE_ONCE_DIR_NAME));
    Ok(PreloadSummary {
        redb_keys,
        wo_keys,
        wo_runs,
        wo_tiers,
        redb_bytes,
        wo_bytes,
        elapsed: t0.elapsed(),
    })
}

// ---------------------------------------------------------------------------
// Transparent Instrumented StateBackend Wrapper (Zero Interception!)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct BackendMetrics {
    commit_latencies_us: Mutex<Vec<u64>>,
    redb_ops: AtomicU64,
    snap_reads_total: AtomicU64,
    snap_read_ns: AtomicU64,
    wo_compactions: AtomicU64,
    wo_compaction_entries: AtomicU64,
    wo_max_runs_seen: AtomicU64,
    wo_live_run_ids: Mutex<BTreeSet<u64>>,
}

struct InstrumentedSnapshot {
    inner: Arc<dyn StateSnapshot>,
    metrics: Arc<BackendMetrics>,
}

impl StateSnapshot for InstrumentedSnapshot {
    fn tx_id(&self) -> u64 {
        self.inner.tx_id()
    }

    fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        let t0 = Instant::now();
        let res = self.inner.get(table, key);
        let dt = t0.elapsed().as_nanos() as u64;
        self.metrics.snap_read_ns.fetch_add(dt, Ordering::Relaxed);
        self.metrics
            .snap_reads_total
            .fetch_add(1, Ordering::Relaxed);
        res
    }

    fn range(&self, table: TableId, start: &[u8], end: &[u8]) -> Result<KvIter, StoreError> {
        self.inner.range(table, start, end)
    }
}

struct InstrumentedBackend {
    inner: RedbEngine,
    metrics: Arc<BackendMetrics>,
}

impl InstrumentedBackend {
    fn open(dir: &Path, cache_bytes: usize) -> Result<(Self, Arc<BackendMetrics>), StoreError> {
        let inner = RedbEngine::open(dir, cache_bytes)?;
        let initial_ids: BTreeSet<u64> = inner
            .snapshot()?
            .get(TableId::NomMeta, WO_MANIFEST_META_KEY)?
            .and_then(|b| WriteOnceManifest::decode(&b).ok())
            .map(|m| m.runs.iter().map(|r| r.run_id).collect())
            .unwrap_or_default();
        let init_len = initial_ids.len() as u64;
        let metrics = Arc::new(BackendMetrics {
            wo_max_runs_seen: AtomicU64::new(init_len),
            wo_live_run_ids: Mutex::new(initial_ids),
            ..BackendMetrics::default()
        });
        Ok((
            Self {
                inner,
                metrics: Arc::clone(&metrics),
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
            metrics: Arc::clone(&self.metrics),
        }))
    }

    fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
        // Observe committed WriteOnceManifest transitions (without altering a single byte!)
        // to count live bounded universal compactions and enforce `runs.len() <= MAX_RUNS`.
        for op in &batch.ops[TableId::NomMeta.idx()] {
            if let TableWrite::Put(k, v) = op {
                if k.as_slice() == WO_MANIFEST_META_KEY {
                    if let Ok(manifest) = WriteOnceManifest::decode(v) {
                        assert!(
                            manifest.runs.len() <= WRITE_ONCE_MAX_RUNS,
                            "WRITE_ONCE_MAX_RUNS violated during commit: {} > {}",
                            manifest.runs.len(),
                            WRITE_ONCE_MAX_RUNS
                        );
                        self.metrics
                            .wo_max_runs_seen
                            .fetch_max(manifest.runs.len() as u64, Ordering::Relaxed);
                        let cur_ids: BTreeSet<u64> =
                            manifest.runs.iter().map(|r| r.run_id).collect();
                        let mut prev_ids = self.metrics.wo_live_run_ids.lock().expect("lock");
                        let obsoleted = prev_ids.difference(&cur_ids).count();
                        if obsoleted > 0 {
                            let new_entries: u64 = manifest
                                .runs
                                .iter()
                                .filter(|r| !prev_ids.contains(&r.run_id))
                                .map(|r| r.entry_count)
                                .sum();
                            self.metrics.wo_compactions.fetch_add(1, Ordering::Relaxed);
                            self.metrics
                                .wo_compaction_entries
                                .fetch_add(new_entries, Ordering::Relaxed);
                        }
                        *prev_ids = cur_ids;
                    }
                }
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

fn clone_dir_files_fast(src_dir: &Path, dst_dir: &Path) -> io::Result<()> {
    if !src_dir.exists() {
        return Ok(());
    }
    fs::create_dir_all(dst_dir)?;
    for entry in fs::read_dir(src_dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.metadata()?.is_file() {
            clone_file_fast(&path, &dst_dir.join(entry.file_name()))?;
        }
    }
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

fn percentile_u64(sorted: &[u64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = (((sorted.len() - 1) as f64) * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)] as f64
}

// ---------------------------------------------------------------------------
// Real `WriteOnceStore` 200,000-Lookup Probe + Exact Bloom FP Accounting
// ---------------------------------------------------------------------------

/// Mirrors `write_once.rs::bloom_hashes` (read-only audit helper to compute exact empirical Bloom
/// false-positive counts directly from committed `run_*.dat` Bloom sections without touching `src/`).
#[inline]
fn wo_bloom_hashes(key: &[u8]) -> (u64, u64) {
    const K1: u64 = 0x9E37_79B9_7F4A_7C15;
    const K2: u64 = 0xBF58_476D_1CE4_E5B9;
    const K3: u64 = 0x94D0_49BB_1331_11EB;
    let mut h1 = K1 ^ (key.len() as u64).wrapping_mul(K2);
    let mut h2 = K3 ^ (key.len() as u64).wrapping_mul(K1);
    let (chunks, rem) = key.as_chunks::<8>();
    for c in chunks {
        let w = u64::from_le_bytes(*c);
        h1 = (h1 ^ w).wrapping_mul(K2);
        h1 = (h1 ^ (h1 >> 31)).wrapping_mul(K3);
        h2 = (h2 ^ w.rotate_left(29)).wrapping_mul(K3);
        h2 = (h2 ^ (h2 >> 27)).wrapping_mul(K1);
    }
    if !rem.is_empty() {
        let mut tail = 0u64;
        for (i, &b) in rem.iter().enumerate() {
            tail |= u64::from(b) << (i * 8);
        }
        h1 = (h1 ^ tail).wrapping_mul(K2);
        h2 = (h2 ^ tail.rotate_left(17)).wrapping_mul(K3);
    }
    let mix = |mut x: u64, a: u64, b: u64| {
        x ^= x >> 30;
        x = x.wrapping_mul(a);
        x ^= x >> 27;
        x = x.wrapping_mul(b);
        x ^ (x >> 31)
    };
    (mix(h1, K2, K3), mix(h2, K3, K2) | 1)
}

struct DiskBloom {
    num_bits: u64,
    k: u8,
    bits: Vec<u8>,
}

impl DiskBloom {
    fn load_from_run(path: &Path) -> io::Result<Self> {
        let mut f = File::open(path)?;
        let len = f.metadata()?.len();
        f.seek(SeekFrom::Start(len - 64))?;
        let mut footer = [0u8; 64];
        f.read_exact(&mut footer)?;
        let bloom_off = u64::from_le_bytes(footer[16..24].try_into().expect("8B"));
        let bloom_len = u64::from_le_bytes(footer[24..32].try_into().expect("8B")) as usize;
        f.seek(SeekFrom::Start(bloom_off))?;
        let mut raw = vec![0u8; bloom_len];
        f.read_exact(&mut raw)?;
        let num_bits = u64::from_le_bytes(raw[0..8].try_into().expect("8B"));
        let k = raw[8];
        if k != WRITE_ONCE_BLOOM_K {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected bloom k={k}, expected {WRITE_ONCE_BLOOM_K}"),
            ));
        }
        Ok(Self {
            num_bits,
            k,
            bits: raw[9..].to_vec(),
        })
    }

    #[inline]
    fn may_contain(&self, key: &[u8]) -> bool {
        let (h1, h2) = wo_bloom_hashes(key);
        for i in 0..u64::from(self.k) {
            let bit = (h1.wrapping_add(i.wrapping_mul(h2)) % self.num_bits) as usize;
            if self.bits[bit >> 3] & (1u8 << (bit & 7)) == 0 {
                return false;
            }
        }
        true
    }
}

/// Reconstructs the exact preloaded write-once key at global ordinal `g in 0..plan.expected_wo_keys()`.
fn materialize_preloaded_wo_key(plan: PreloadPlan, accounts: &[[u8; 20]], mut g: usize) -> Vec<u8> {
    let n_acct = accounts.len();
    let mut h32 = [0u8; 32];

    if g < plan.mom_height_by_hash {
        let mut k = vec![0u8; 33];
        k[0] = 0x01;
        fill_monotonic_hash32(&mut h32, g, plan.mom_height_by_hash, 0x0101_0101);
        k[1..33].copy_from_slice(&h32);
        return k;
    }
    g -= plan.mom_height_by_hash;

    if g < plan.acct_height_by_hash {
        let (ai, j) = unbucket(g, plan.acct_height_by_hash, n_acct);
        let n_01 = bucket_share(plan.acct_height_by_hash, ai, n_acct);
        let mut k = vec![0u8; 54];
        k[0] = 0x03;
        k[1..21].copy_from_slice(&accounts[ai]);
        k[21] = 0x01;
        fill_monotonic_hash32(&mut h32, j, n_01, 0x0301_0000 ^ (ai as u64));
        k[22..54].copy_from_slice(&h32);
        return k;
    }
    g -= plan.acct_height_by_hash;

    if g < plan.acct_block_by_height {
        let (ai, j) = unbucket(g, plan.acct_block_by_height, n_acct);
        let mut k = vec![0u8; 30];
        k[0] = 0x03;
        k[1..21].copy_from_slice(&accounts[ai]);
        k[21] = 0x02;
        k[22..30].copy_from_slice(&((j as u64) + 1).to_be_bytes());
        return k;
    }
    g -= plan.acct_block_by_height;

    if g < plan.recv_marker {
        let (ai, j) = unbucket(g, plan.recv_marker, n_acct);
        let n_06 = bucket_share(plan.recv_marker, ai, n_acct);
        let mut k = vec![0u8; 54];
        k[0] = 0x03;
        k[1..21].copy_from_slice(&accounts[ai]);
        k[21] = 0x06;
        fill_monotonic_hash32(&mut h32, j, n_06, 0x0306_0000 ^ (ai as u64));
        k[22..54].copy_from_slice(&h32);
        return k;
    }
    g -= plan.recv_marker;

    if g < plan.mb_perm_unrecv {
        let (ai, j) = unbucket(g, plan.mb_perm_unrecv, n_acct);
        let n_04 = bucket_share(plan.mb_perm_unrecv, ai, n_acct);
        let mut k = vec![0u8; 54];
        k[0] = 0x04;
        k[1..21].copy_from_slice(&accounts[ai]);
        k[21] = 0x04;
        fill_monotonic_hash32(&mut h32, j, n_04, 0x0404_0000 ^ (ai as u64));
        k[22..54].copy_from_slice(&h32);
        return k;
    }
    g -= plan.mb_perm_unrecv;

    if g < plan.mb_block_recv {
        let (ai, j) = unbucket(g, plan.mb_block_recv, n_acct);
        let n_06 = bucket_share(plan.mb_block_recv, ai, n_acct);
        let mut k = vec![0u8; 54];
        k[0] = 0x04;
        k[1..21].copy_from_slice(&accounts[ai]);
        k[21] = 0x06;
        fill_monotonic_hash32(&mut h32, j, n_06, 0x0406_0000 ^ (ai as u64));
        k[22..54].copy_from_slice(&h32);
        return k;
    }
    g -= plan.mb_block_recv;

    if g < plan.blk_confirm_height {
        let mut k = vec![0u8; 33];
        k[0] = 0x05;
        fill_monotonic_hash32(&mut h32, g, plan.blk_confirm_height, 0x0505_0505);
        k[1..33].copy_from_slice(&h32);
        return k;
    }
    g -= plan.blk_confirm_height;

    let mut k = vec![0u8; 33];
    k[0] = 0x09;
    fill_monotonic_hash32(&mut h32, g, plan.acct_header_by_hash, 0x0909_0909);
    k[1..33].copy_from_slice(&h32);
    k
}

fn generate_negative_wo_keys(accounts: &[[u8; 20]], count: usize) -> Vec<Vec<u8>> {
    let mut keys = Vec::with_capacity(count);
    let n_acct = accounts.len().max(1);
    for i in 0..count {
        let r = splitmix64(0xDEAD_BEEF_CAFE_0000 ^ (i as u64));
        let mut h32 = [0u8; 32];
        fill_pseudo(&mut h32, r);
        let bucket = (r as usize) % 7;
        let k = match bucket {
            0 => {
                let mut v = vec![0u8; 33];
                v[0] = 0x01;
                v[1..33].copy_from_slice(&h32);
                v
            }
            1 => {
                let mut v = vec![0u8; 33];
                v[0] = 0x05;
                v[1..33].copy_from_slice(&h32);
                v
            }
            2 => {
                let mut v = vec![0u8; 33];
                v[0] = 0x09;
                v[1..33].copy_from_slice(&h32);
                v
            }
            3..=6 => {
                let addr = &accounts[(r >> 16) as usize % n_acct];
                let mut v = vec![0u8; 54];
                let (p, sub) = match bucket {
                    3 => (0x03, 0x01),
                    4 => (0x03, 0x06),
                    5 => (0x04, 0x04),
                    _ => (0x04, 0x06),
                };
                v[0] = p;
                v[1..21].copy_from_slice(addr);
                v[21] = sub;
                v[22..54].copy_from_slice(&h32);
                v
            }
            _ => unreachable!(),
        };
        debug_assert!(is_write_once_key(&k));
        keys.push(k);
    }
    keys
}

#[derive(Clone, Debug)]
struct WoLookupProbeResult {
    scale_label: String,
    phase: String,
    batch_size: usize,
    active_runs: usize,
    tier_summary: String,
    wo_entries: u64,
    pos_count: usize,
    pos_block_body_count: usize,
    pos_lookups_s: f64,
    pos_p50_us: f64,
    pos_p95_us: f64,
    pos_p99_us: f64,
    pos_disk_r_mib: f64,
    neg_count: usize,
    neg_lookups_s: f64,
    neg_p50_ns: f64,
    neg_p95_ns: f64,
    neg_p99_ns: f64,
    neg_disk_r_mib: f64,
    bloom_fp_per_run_pct: f64,
    bloom_fp_any_run_pct: f64,
    recent_verified: usize,
}

#[allow(clippy::too_many_arguments)]
fn run_write_once_lookup_probe(
    store: &VersionedStore,
    run_dir: &Path,
    plan: PreloadPlan,
    accounts: &[[u8; 20]],
    trace_wo_keys: &[Vec<u8>],
    scale_label: &str,
    phase: &str,
    batch_size: usize,
    count: usize,
    verify_recent: bool,
) -> Result<WoLookupProbeResult, Box<dyn std::error::Error>> {
    let wo_total = plan.expected_wo_keys();
    let manifest = store.write_once_manifest();
    let active_runs = manifest.runs.len();
    let tier_summary = format_tier_summary(&manifest);
    let wo_entries = store.write_once_entry_count_estimate();

    // Sample `count` uniformly random positive keys across ALL 8 write-once prefixes (28.14M hash
    // keys + 3.29M 0x03||addr||0x02 block bodies at tip) WITHOUT sorting.
    let mut pos_keys = Vec::with_capacity(count);
    let mut pos_block_body_count = 0usize;
    for i in 0..count {
        let g = (splitmix64(0xABCD_1234_5678_9000 ^ (i as u64)) as usize) % wo_total;
        let k = materialize_preloaded_wo_key(plan, accounts, g);
        if k.len() == 30 && k[0] == 0x03 && k[21] == 0x02 {
            pos_block_body_count += 1;
        }
        debug_assert!(is_write_once_key(&k));
        pos_keys.push(k);
    }

    let neg_keys = generate_negative_wo_keys(accounts, count);
    let view = store.frontier_view();

    // 1. Positive lookups via FrontierView::get (100% must return Ok(Some(_))).
    let io_pos0 = sample_proc_io();
    let mut pos_ns = Vec::with_capacity(count);
    let mut checksum = 0usize;
    let t_pos = Instant::now();
    for k in &pos_keys {
        let t0 = Instant::now();
        let val = view.get(TableId::NomState, k)?.ok_or_else(|| {
            format!(
                "positive write-once lookup missed preloaded key prefix={:#x} len={}",
                k[0],
                k.len()
            )
        })?;
        pos_ns.push(t0.elapsed().as_nanos() as u64);
        checksum = checksum.wrapping_add(val.len());
    }
    let pos_wall_s = t_pos.elapsed().as_secs_f64();
    let io_pos1 = sample_proc_io();
    std::hint::black_box(checksum);

    pos_ns.sort_unstable();
    let pos_disk_r_mib = match (io_pos0, io_pos1) {
        (Some(a), Some(b)) => {
            b.disk_read_bytes.saturating_sub(a.disk_read_bytes) as f64 / (MIB as f64)
        }
        _ => 0.0,
    };

    // 2. Negative lookups via FrontierView::get (100% must return Ok(None)).
    let io_neg0 = sample_proc_io();
    let mut neg_ns = Vec::with_capacity(count);
    let t_neg = Instant::now();
    for k in &neg_keys {
        let t0 = Instant::now();
        let found = view.get(TableId::NomState, k)?;
        neg_ns.push(t0.elapsed().as_nanos() as u64);
        if found.is_some() {
            return Err("unexpected hit on synthetic negative write-once key".into());
        }
    }
    let neg_wall_s = t_neg.elapsed().as_secs_f64();
    let io_neg1 = sample_proc_io();
    neg_ns.sort_unstable();
    let neg_disk_r_mib = match (io_neg0, io_neg1) {
        (Some(a), Some(b)) => {
            b.disk_read_bytes.saturating_sub(a.disk_read_bytes) as f64 / (MIB as f64)
        }
        _ => 0.0,
    };

    // 3. Sanity-verify newly committed trace write-once keys when post-replay.
    let mut recent_verified = 0usize;
    if verify_recent {
        let recent_n = trace_wo_keys.len().min(2_000);
        let step = (trace_wo_keys.len() / recent_n.max(1)).max(1);
        for k in trace_wo_keys.iter().step_by(step).take(recent_n) {
            if view.get(TableId::NomState, k)?.is_none() {
                return Err(format!(
                    "newly committed trace write-once key missing from FrontierView prefix={:#x}",
                    k[0]
                )
                .into());
            }
            recent_verified += 1;
        }
    }

    // 4. Exact empirical Bloom false-positive audit over all active committed runs.
    let wo_dir = run_dir.join(WRITE_ONCE_DIR_NAME);
    let mut blooms = Vec::with_capacity(manifest.runs.len());
    for rm in &manifest.runs {
        let p = wo_dir.join(format!("run_{:06}.dat", rm.run_id));
        blooms.push(DiskBloom::load_from_run(&p)?);
    }
    let mut total_run_fps = 0u64;
    let mut any_run_fps = 0u64;
    for k in &neg_keys {
        let mut hit_any = false;
        for b in &blooms {
            if b.may_contain(k) {
                total_run_fps += 1;
                hit_any = true;
            }
        }
        if hit_any {
            any_run_fps += 1;
        }
    }
    let bloom_fp_per_run_pct = if !blooms.is_empty() && count > 0 {
        (total_run_fps as f64 * 100.0) / ((count * blooms.len()) as f64)
    } else {
        0.0
    };
    let bloom_fp_any_run_pct = if count > 0 {
        (any_run_fps as f64 * 100.0) / (count as f64)
    } else {
        0.0
    };

    Ok(WoLookupProbeResult {
        scale_label: scale_label.to_string(),
        phase: phase.to_string(),
        batch_size,
        active_runs,
        tier_summary,
        wo_entries,
        pos_count: count,
        pos_block_body_count,
        pos_lookups_s: count as f64 / pos_wall_s,
        pos_p50_us: percentile_u64(&pos_ns, 0.50) / 1000.0,
        pos_p95_us: percentile_u64(&pos_ns, 0.95) / 1000.0,
        pos_p99_us: percentile_u64(&pos_ns, 0.99) / 1000.0,
        pos_disk_r_mib,
        neg_count: count,
        neg_lookups_s: count as f64 / neg_wall_s,
        neg_p50_ns: percentile_u64(&neg_ns, 0.50),
        neg_p95_ns: percentile_u64(&neg_ns, 0.95),
        neg_p99_ns: percentile_u64(&neg_ns, 0.99),
        neg_disk_r_mib,
        bloom_fp_per_run_pct,
        bloom_fp_any_run_pct,
        recent_verified,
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

// ---------------------------------------------------------------------------
// Single Integrated VersionedStore + WriteOnceStore Trial
// ---------------------------------------------------------------------------

/// Salts write-once keys deterministically on replay pass `pass >= 1` so every extended-pass
/// momentum writes brand-new unique write-once keys while updating the exact same mutable account
/// and contract slots in `redb`.
fn salt_record_for_pass(rec: &TraceRecord, pass: usize) -> Result<(Hash, Patch), StoreError> {
    if pass == 0 {
        return Ok((rec.hash, Patch::from_dump(&rec.user_patch_dump)?));
    }
    let salt_u32 = (pass as u32).wrapping_mul(0x9E37_79B9);
    let mut hb = *rec.hash.as_bytes();
    let tail = u32::from_le_bytes(hb[28..32].try_into().expect("4B")) ^ salt_u32;
    hb[28..32].copy_from_slice(&tail.to_le_bytes());
    let new_hash = Hash::from(hb);

    let orig = Patch::from_dump(&rec.user_patch_dump)?;
    let mut out = Patch::with_capacity(orig.len());
    for (k, opt_v) in orig.iter() {
        if is_write_once_key(k) {
            let mut nk = k.to_vec();
            if nk.len() == 30 && nk[0] == 0x03 && nk[21] == 0x02 {
                let bh = u64::from_be_bytes(nk[22..30].try_into().expect("8B"));
                nk[22..30].copy_from_slice(&(bh + (pass as u64) * 1_000_000).to_be_bytes());
            } else if nk.len() >= 4 {
                let n = nk.len();
                let kt = u32::from_le_bytes(nk[n - 4..n].try_into().expect("4B")) ^ salt_u32;
                nk[n - 4..n].copy_from_slice(&kt.to_le_bytes());
            }
            match opt_v {
                Some(v) => out.put(&nk, v),
                None => out.delete(&nk),
            }
        } else {
            match opt_v {
                Some(v) => out.put(k, v),
                None => out.delete(k),
            }
        }
    }
    Ok((new_hash, out))
}

#[derive(Clone)]
struct BenchRunResult {
    scale_label: String,
    group_key: String,
    redb_preloaded_keys: usize,
    wo_preloaded_keys: usize,
    total_momentums: usize,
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
    snap_read_sum_ms: f64,
    snap_reads_total: u64,
    wo_runs_initial: usize,
    wo_runs_max: usize,
    wo_runs_final: usize,
    wo_final_tiers: String,
    wo_compactions: u64,
    wo_compaction_entries: u64,
    wo_bloom_mib: f64,
    wo_index_mib: f64,
    wo_disk_initial_mib: f64,
    wo_disk_delta_mib: f64,
    db_initial_mib: f64,
    db_delta_mib: f64,
    history_mib: f64,
    os_logical_write_mib: f64,
    os_disk_write_mib: f64,
    os_disk_read_mib: f64,
    write_amp_logical: f64,
    write_amp_disk: f64,
    open_rss_mib: f64,
    cur_rss_mib: f64,
    peak_rss_mib: f64,
    used_proc_rusage: bool,
    replay_cache_hit_pct: f64,
    hot_probe_hit_pct: f64,
    hot_probe_ns_per_get: f64,
    pre_lookup_probe: Option<WoLookupProbeResult>,
    lookup_probe: Option<WoLookupProbeResult>,
}

#[allow(clippy::too_many_arguments)]
fn run_single_bench(
    dataset: &TraceDataset,
    fixture_dir: &Path,
    run_dir: &Path,
    scale_label: &str,
    group_key: &str,
    plan: PreloadPlan,
    accounts: &[[u8; 20]],
    passes: usize,
    batch_size: usize,
    max_age: Duration,
    hot_cache_mib: usize,
    redb_cache_mib: usize,
    pre_lookup_count: usize,
    lookup_count: usize,
) -> Result<BenchRunResult, Box<dyn std::error::Error>> {
    if run_dir.exists() {
        fs::remove_dir_all(run_dir)?;
    }
    fs::create_dir_all(run_dir)?;

    let fixture_db = fixture_dir.join("state.db");
    let run_db_path = run_dir.join("state.db");
    clone_file_fast(&fixture_db, &run_db_path)?;
    clone_dir_files_fast(
        &fixture_dir.join(WRITE_ONCE_DIR_NAME),
        &run_dir.join(WRITE_ONCE_DIR_NAME),
    )?;

    let db_initial_bytes = fs::metadata(&run_db_path)?.len();
    let wo_initial_bytes = dir_total_bytes(&run_dir.join(WRITE_ONCE_DIR_NAME));

    let (backend, metrics) = InstrumentedBackend::open(run_dir, redb_cache_mib * MIB)?;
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
    let mut store =
        VersionedStore::from_parts_in_dir(Arc::new(backend), height_log, Some(run_dir), cfg)?;

    let wo_runs_initial = store.write_once_run_count();
    let expected_wo = plan.expected_wo_keys() as u64;
    let actual_wo = store.write_once_entry_count_estimate();
    if actual_wo != expected_wo {
        return Err(format!(
            "preloaded WriteOnceStore entry mismatch: expected {expected_wo}, got {actual_wo}"
        )
        .into());
    }

    // Optional pre-replay cold point-lookup probe (e.g. exact 12x2.62M equal cold runs before any compaction).
    let pre_lookup_probe = if pre_lookup_count > 0 && plan.expected_wo_keys() > 0 {
        Some(run_write_once_lookup_probe(
            &store,
            run_dir,
            plan,
            accounts,
            &dataset.trace_wo_keys,
            scale_label,
            "pre-replay",
            batch_size,
            pre_lookup_count,
            false,
        )?)
    } else {
        None
    };

    let io_before = sample_proc_io();
    let open_rss_mib = io_before
        .map(|s| s.phys_footprint as f64 / (MIB as f64))
        .unwrap_or(0.0);

    let mut early_wall_s = 0.0f64;
    let mut tip_wall_s = 0.0f64;
    let t_start = Instant::now();
    let mut h = 0u64;

    for pass in 0..passes {
        let t_pass_start = Instant::now();
        let mut t_pass_mid = t_pass_start;
        for (idx, rec) in dataset.records.iter().enumerate() {
            h += 1;
            let (mom_hash, nom_patch) = salt_record_for_pass(rec, pass)?;
            let input = MomentumCommitInput::nom_only(
                HashHeight::new(mom_hash, h),
                rec.momentum_proto.clone(),
                nom_patch,
            );
            store.stage_momentum(input)?;
            assert!(
                store.write_once_run_count() <= WRITE_ONCE_MAX_RUNS,
                "WRITE_ONCE_MAX_RUNS exceeded during replay"
            );
            if idx + 1 == EARLY_WINDOW_LEN {
                store.drain()?;
                t_pass_mid = Instant::now();
            }
        }
        store.drain()?;
        let t_pass_end = Instant::now();
        early_wall_s += (t_pass_mid - t_pass_start).as_secs_f64();
        tip_wall_s += (t_pass_end - t_pass_mid).as_secs_f64();
    }
    let t_end = Instant::now();
    let io_after = sample_proc_io();

    let (wo_bloom_bytes, wo_index_bytes) = store.write_once_ram_bytes();
    let wo_runs_final = store.write_once_run_count();
    assert!(wo_runs_final <= WRITE_ONCE_MAX_RUNS);
    let wo_final_tiers = format_tier_summary(&store.write_once_manifest());

    let replay_stats = store.hot_cache().stats();
    let replay_hits = replay_stats.hits_present + replay_stats.hits_absent;
    let replay_probes = replay_hits + replay_stats.misses + replay_stats.stale_tx;
    let replay_cache_hit_pct = if replay_probes > 0 {
        (replay_hits as f64 * 100.0) / (replay_probes as f64)
    } else {
        0.0
    };

    // Post-replay hot mutable probe via FrontierView::get -> HotStateCache.
    let (hot_probe_hit_pct, hot_probe_ns_per_get) = run_hot_read_probe(&store, &dataset.hot_keys)?;

    // Mandatory post-replay real WriteOnceStore point-lookup probe (when enabled).
    let lookup_probe = if lookup_count > 0 && plan.expected_wo_keys() > 0 {
        Some(run_write_once_lookup_probe(
            &store,
            run_dir,
            plan,
            accounts,
            &dataset.trace_wo_keys,
            scale_label,
            "post-replay",
            batch_size,
            lookup_count,
            true,
        )?)
    } else {
        None
    };

    store.stop()?;

    let db_final_bytes = fs::metadata(&run_db_path)?.len();
    let history_bytes = dir_total_bytes(&run_dir.join("history"));
    let wo_final_bytes = dir_total_bytes(&run_dir.join(WRITE_ONCE_DIR_NAME));

    let total_wall_s = (t_end - t_start).as_secs_f64();

    let total_momentums = dataset.records.len() * passes;
    let total_moms = total_momentums as f64;
    let early_moms = (EARLY_WINDOW_LEN * passes) as f64;
    let tip_moms = ((dataset.records.len() - EARLY_WINDOW_LEN) * passes) as f64;
    let total_ops = ((dataset.early_ops + dataset.tip_ops) * passes) as f64;
    let logical_patch_bytes =
        ((dataset.early_logical_bytes + dataset.tip_logical_bytes) * passes) as f64;

    let mut commit_us = metrics.commit_latencies_us.lock().expect("lock").clone();
    commit_us.sort_unstable();
    let commits = commit_us.len();
    let commit_p50_ms = percentile_u64(&commit_us, 0.50) / 1000.0;
    let commit_p99_ms = percentile_u64(&commit_us, 0.99) / 1000.0;
    let commit_max_ms = commit_us.last().copied().unwrap_or(0) as f64 / 1000.0;
    let commit_sum_ms = commit_us.iter().sum::<u64>() as f64 / 1000.0;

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
            _ => {
                let delta = db_final_bytes.saturating_sub(db_initial_bytes)
                    + history_bytes
                    + wo_final_bytes.saturating_sub(wo_initial_bytes);
                (delta as f64, delta as f64, 0.0, 0.0, 0.0, false)
            }
        };

    // Clean up this temporary run directory immediately to keep scratch usage minimal.
    fs::remove_dir_all(run_dir)?;

    Ok(BenchRunResult {
        scale_label: scale_label.to_string(),
        group_key: group_key.to_string(),
        redb_preloaded_keys: plan.expected_redb_keys(),
        wo_preloaded_keys: plan.expected_wo_keys(),
        total_momentums,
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
        snap_read_sum_ms: metrics.snap_read_ns.load(Ordering::Relaxed) as f64 / 1_000_000.0,
        snap_reads_total: metrics.snap_reads_total.load(Ordering::Relaxed),
        wo_runs_initial,
        wo_runs_max: metrics.wo_max_runs_seen.load(Ordering::Relaxed) as usize,
        wo_runs_final,
        wo_final_tiers,
        wo_compactions: metrics.wo_compactions.load(Ordering::Relaxed),
        wo_compaction_entries: metrics.wo_compaction_entries.load(Ordering::Relaxed),
        wo_bloom_mib: wo_bloom_bytes as f64 / (MIB as f64),
        wo_index_mib: wo_index_bytes as f64 / (MIB as f64),
        wo_disk_initial_mib: wo_initial_bytes as f64 / (MIB as f64),
        wo_disk_delta_mib: (wo_final_bytes as f64 - wo_initial_bytes as f64) / (MIB as f64),
        db_initial_mib: db_initial_bytes as f64 / (MIB as f64),
        db_delta_mib: (db_final_bytes as f64 - db_initial_bytes as f64) / (MIB as f64),
        history_mib: history_bytes as f64 / (MIB as f64),
        os_logical_write_mib: os_log_w / (MIB as f64),
        os_disk_write_mib: os_disk_w / (MIB as f64),
        os_disk_read_mib: os_disk_r / (MIB as f64),
        write_amp_logical: os_log_w / logical_patch_bytes,
        write_amp_disk: os_disk_w / logical_patch_bytes,
        open_rss_mib,
        cur_rss_mib: cur_rss,
        peak_rss_mib: peak_rss,
        used_proc_rusage,
        replay_cache_hit_pct,
        hot_probe_hit_pct,
        hot_probe_ns_per_get,
        pre_lookup_probe,
        lookup_probe,
    })
}

/// Isolated [`WriteOnceStore`] micro-benchmark measuring exact `prepare_commit` + `fdatasync` +
/// universal size-tiered compaction latencies (including multi-level cascades).
fn run_write_once_isolated(
    dataset: &TraceDataset,
    work_dir: &Path,
    batches: &[usize],
    passes: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    println!(
        "\n=== Isolated WriteOnceStore Prepare + Universal Compaction Micro-Probe ({} momentums, {}-bit k={} Bloom, MAX_RUNS={}) ===",
        dataset.records.len() * passes,
        WRITE_ONCE_BLOOM_BITS_PER_KEY,
        WRITE_ONCE_BLOOM_K,
        WRITE_ONCE_MAX_RUNS
    );
    println!(
        "| Batch | Commits | Plain Flushes | Plain p50/p99 (ms) | Compactions | Per-Compaction Tier/Entries/Lat (ms) | Final Runs (Tiers) | On-Disk (MiB) | Bloom/Idx (KiB) |"
    );
    println!("|---:|---:|---:|---|---:|---|---|---:|---:|");

    type RawWoEntry = (Vec<u8>, Option<Vec<u8>>);
    let mut per_pass_mom_wo: Vec<Vec<Vec<RawWoEntry>>> = Vec::with_capacity(passes);
    for pass in 0..passes {
        let mut per_mom = Vec::with_capacity(dataset.records.len());
        for (idx, rec) in dataset.records.iter().enumerate() {
            let h = (pass * dataset.records.len() + idx + 1) as u64;
            let (mom_hash, p) = salt_record_for_pass(rec, pass)?;
            let mut entries = Vec::new();
            let mut k01 = vec![0u8; 33];
            k01[0] = 0x01;
            k01[1..33].copy_from_slice(mom_hash.as_bytes());
            entries.push((k01, Some(h.to_be_bytes().to_vec())));
            for (k, opt_v) in p.iter() {
                if is_write_once_key(k) {
                    entries.push((k.to_vec(), opt_v.map(<[u8]>::to_vec)));
                }
            }
            per_mom.push(entries);
        }
        per_pass_mom_wo.push(per_mom);
    }

    for &batch in batches {
        let dir = work_dir.join(format!("wo_iso_{batch}"));
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        fs::create_dir_all(&dir)?;

        let wo = WriteOnceStore::open(Some(&dir), None)?;
        let mut plain_us = Vec::new();
        let mut compact_events: Vec<String> = Vec::new();
        let mut total_commits = 0usize;

        for (pass, per_mom) in per_pass_mom_wo.iter().enumerate() {
            let h_base = (pass * dataset.records.len()) as u64;
            for &(win_start, win_end) in &[
                (0usize, EARLY_WINDOW_LEN),
                (EARLY_WINDOW_LEN, dataset.records.len()),
            ] {
                let mut i = win_start;
                while i < win_end {
                    let end = (i + batch).min(win_end);
                    let mut entries = Vec::new();
                    for mom_ops in &per_mom[i..end] {
                        entries.extend(mom_ops.iter().cloned());
                    }
                    let prev_ids: BTreeSet<u64> =
                        wo.manifest().runs.iter().map(|r| r.run_id).collect();
                    let t0 = Instant::now();
                    let prepared =
                        wo.prepare_commit(entries, h_base + (i as u64) + 1, h_base + (end as u64))?;
                    let dt_us = t0.elapsed().as_micros() as u64;
                    let new_manifest = prepared.manifest().clone();
                    let cur_ids: BTreeSet<u64> =
                        new_manifest.runs.iter().map(|r| r.run_id).collect();
                    let obsoleted = prev_ids.difference(&cur_ids).count();
                    let _ = wo.activate_committed(prepared);
                    assert!(wo.run_count() <= WRITE_ONCE_MAX_RUNS);
                    total_commits += 1;
                    if obsoleted > 0 {
                        let new_runs: Vec<String> = new_manifest
                            .runs
                            .iter()
                            .filter(|r| !prev_ids.contains(&r.run_id))
                            .map(|r| format!("T{}({})", r.level, r.entry_count))
                            .collect();
                        compact_events.push(format!(
                            "c{total_commits}:{}->{}:{:.2}ms",
                            obsoleted + 1,
                            new_runs.join("+"),
                            dt_us as f64 / 1000.0
                        ));
                    } else {
                        plain_us.push(dt_us);
                    }
                    i = end;
                }
            }
        }

        plain_us.sort_unstable();
        let (bloom_b, idx_b) = wo.ram_usage_bytes();
        let final_runs = wo.run_count();
        let final_tiers = format_tier_summary(&wo.manifest());
        let disk_mib = dir_total_bytes(&dir.join(WRITE_ONCE_DIR_NAME)) as f64 / (MIB as f64);
        let compact_str = if compact_events.is_empty() {
            "none".to_string()
        } else {
            compact_events.join("; ")
        };

        println!(
            "| {:>5} | {:>7} | {:>13} | {:>6.2} / {:<6.2} | {:>11} | {} | {} ({}) | {:>13.2} | {:>6.1} / {:<6.1} |",
            batch,
            total_commits,
            plain_us.len(),
            percentile_u64(&plain_us, 0.50) / 1000.0,
            percentile_u64(&plain_us, 0.99) / 1000.0,
            compact_events.len(),
            compact_str,
            final_runs,
            final_tiers,
            disk_mib,
            bloom_b as f64 / 1024.0,
            idx_b as f64 / 1024.0,
        );
        drop(wo);
        fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

/// Standalone `HeightLog` micro-benchmark measuring pure `append_batch` + `fdatasync` speed.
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
    let dummy_rb = [0u8; 280];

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
            percentile_u64(&batch_us, 0.50) / 1000.0,
            percentile_u64(&batch_us, 0.99) / 1000.0,
            disk_sz,
            os_disk_w / (MIB as f64),
            os_disk_w / logical_bytes,
        );
        drop(log);
        fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// CLI Parsing & Reporting
// ---------------------------------------------------------------------------

struct CliArgs {
    trace_path: PathBuf,
    work_dir: PathBuf,
    scales: Vec<(String, usize)>,
    wo_layout: WoPreloadLayout,
    passes: usize,
    batches: Vec<usize>,
    max_age_ms: u64,
    hot_caches_mib: Vec<usize>,
    redb_caches_mib: Vec<usize>,
    repeats: usize,
    lookup_count: usize,
    pre_lookup: bool,
    lookup_all_scales: bool,
    run_iso_wo: bool,
    run_iso_hlog: bool,
    run_cache_sweep: bool,
    cleanup_fixtures: bool,
}

fn parse_wo_layout(tok: &str) -> Result<WoPreloadLayout, String> {
    match tok.trim() {
        "tiered12" => Ok(WoPreloadLayout::Tiered12),
        "equal12" => Ok(WoPreloadLayout::Equal12),
        "equal4" => Ok(WoPreloadLayout::Equal4),
        other => Err(format!(
            "unknown --wo-layout {other:?}: expected tiered12, equal12, or equal4"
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
        work_dir: PathBuf::from("test/.scratch/p1c-tip-scale"),
        scales: vec![
            ("0_clean".into(), 0),
            ("1M".into(), 1_000_000),
            ("10M".into(), 10_000_000),
            ("tip_40.4M".into(), TIP_TOTAL_LIVE_KEYS),
        ],
        wo_layout: WoPreloadLayout::Tiered12,
        passes: 1,
        batches: vec![1024, 4096],
        max_age_ms: 250,
        hot_caches_mib: vec![512],
        redb_caches_mib: vec![256],
        repeats: 3,
        lookup_count: 100_000,
        pre_lookup: false,
        lookup_all_scales: false,
        run_iso_wo: true,
        run_iso_hlog: false,
        run_cache_sweep: false,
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
            "--wo-layout" => {
                let raw = it.next().ok_or("missing --wo-layout value")?;
                args.wo_layout = parse_wo_layout(&raw)?;
            }
            "--passes" => {
                let raw = it.next().ok_or("missing --passes value")?;
                args.passes = raw
                    .trim()
                    .parse::<usize>()
                    .map_err(|e| format!("bad --passes {raw}: {e}"))?
                    .max(1);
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
            "--lookup-count" => {
                let raw = it.next().ok_or("missing --lookup-count value")?;
                args.lookup_count = raw
                    .trim()
                    .parse::<usize>()
                    .map_err(|e| format!("bad --lookup-count {raw}: {e}"))?;
            }
            "--pre-lookup" => args.pre_lookup = true,
            "--lookup-all-scales" => args.lookup_all_scales = true,
            "--iso-wo" => args.run_iso_wo = true,
            "--no-iso-wo" => args.run_iso_wo = false,
            "--iso-hlog" => args.run_iso_hlog = true,
            "--no-iso-hlog" => args.run_iso_hlog = false,
            "--cache-sweep" => args.run_cache_sweep = true,
            "--keep-fixtures" => args.cleanup_fixtures = false,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(args)
}

fn median_f64(vals: &[f64]) -> f64 {
    let mut s = vals.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let n = s.len();
    if n == 0 {
        0.0
    } else if n % 2 == 1 {
        s[n / 2]
    } else {
        0.5 * (s[n / 2 - 1] + s[n / 2])
    }
}

fn print_result_row(r: &BenchRunResult) {
    println!(
        "| {:<12} | {:>9} | {:>10} | {:>5} | {:>5} | {:>4} | {:>4} | {:>9.1} | {:>9.1} | {:>9.1} | {:>9.0} | {:>7.2} | {:>7.2} | {:>6.1} | {:>6.1} | {:>6.2}x | {:>6.2}x | {:>5.1}% | {:>5.1}% | {:>6.0} |",
        r.scale_label,
        r.redb_preloaded_keys,
        r.wo_preloaded_keys,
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
        r.write_amp_logical,
        r.write_amp_disk,
        r.replay_cache_hit_pct,
        r.hot_probe_hit_pct,
        r.hot_probe_ns_per_get,
    );
}

fn print_per_column_medians(results: &[BenchRunResult]) {
    let mut groups: Vec<(String, Vec<&BenchRunResult>)> = Vec::new();
    for r in results {
        if let Some((_, list)) = groups.iter_mut().find(|(k, _)| k == &r.group_key) {
            list.push(r);
        } else {
            groups.push((r.group_key.clone(), vec![r]));
        }
    }
    if !groups.iter().any(|(_, v)| v.len() >= 2) {
        return;
    }

    println!(
        "\n=== Strict Per-Column Medians Across Independent Repeats (`N29` Exact Per-Column Summary) ==="
    );
    println!(
        "| Group | N | Moms | Batch | Med mom/s [min..max] | Med Erl / Tip mom/s | Med kv_ops/s | Med Commits (Compacts) | Med c_p50/p99 ms | Med WA_log/WA_dsk | Med DiskR MiB | Med RepHit | Med HotHit (ns) | Runs (i->max->f) | WO RAM (B+I MiB) |"
    );
    println!("|---|---:|---:|---:|---|---|---:|---|---|---|---|---:|---|---|---|");
    for (gkey, rows) in groups {
        let n = rows.len();
        let all: Vec<f64> = rows.iter().map(|r| r.total_mom_s).collect();
        let min_m = all.iter().copied().fold(f64::INFINITY, f64::min);
        let max_m = all.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let erl: Vec<f64> = rows.iter().map(|r| r.early_mom_s).collect();
        let tip: Vec<f64> = rows.iter().map(|r| r.tip_mom_s).collect();
        let ops: Vec<f64> = rows.iter().map(|r| r.kv_ops_s).collect();
        let com: Vec<f64> = rows.iter().map(|r| r.commits as f64).collect();
        let cmp: Vec<f64> = rows.iter().map(|r| r.wo_compactions as f64).collect();
        let cp50: Vec<f64> = rows.iter().map(|r| r.commit_p50_ms).collect();
        let cp99: Vec<f64> = rows.iter().map(|r| r.commit_p99_ms).collect();
        let wal: Vec<f64> = rows.iter().map(|r| r.write_amp_logical).collect();
        let wad: Vec<f64> = rows.iter().map(|r| r.write_amp_disk).collect();
        let dkr: Vec<f64> = rows.iter().map(|r| r.os_disk_read_mib).collect();
        let rep: Vec<f64> = rows.iter().map(|r| r.replay_cache_hit_pct).collect();
        let hot: Vec<f64> = rows.iter().map(|r| r.hot_probe_hit_pct).collect();
        let hns: Vec<f64> = rows.iter().map(|r| r.hot_probe_ns_per_get).collect();
        let bmb: Vec<f64> = rows.iter().map(|r| r.wo_bloom_mib).collect();
        let imb: Vec<f64> = rows.iter().map(|r| r.wo_index_mib).collect();
        let r0 = rows[0];
        let max_seen = rows.iter().map(|r| r.wo_runs_max).max().unwrap_or(0);
        println!(
            "| {} | {} | {} | {} | {:.1} [{:.1}..{:.1}] | {:.1} / {:.1} | {:.0} | {:.0} ({:.0}) | {:.2} / {:.2} | {:.2}x / {:.2}x | {:.2} | {:.1}% | {:.1}% ({:.0}) | {}->{}->{} ({}) | {:.2} ({:.2}+{:.2}) |",
            gkey,
            n,
            r0.total_momentums,
            r0.batch_size,
            median_f64(&all),
            min_m,
            max_m,
            median_f64(&erl),
            median_f64(&tip),
            median_f64(&ops),
            median_f64(&com),
            median_f64(&cmp),
            median_f64(&cp50),
            median_f64(&cp99),
            median_f64(&wal),
            median_f64(&wad),
            median_f64(&dkr),
            median_f64(&rep),
            median_f64(&hot),
            median_f64(&hns),
            r0.wo_runs_initial,
            max_seen,
            r0.wo_runs_final,
            r0.wo_final_tiers,
            median_f64(&bmb) + median_f64(&imb),
            median_f64(&bmb),
            median_f64(&imb),
        );
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args()?;
    fs::create_dir_all(&args.work_dir)?;

    println!(
        "=== Phase 1c Bounded WriteOnceStore Tip-Scale Exit Gate (`B4 + C5`, MAX_RUNS={}, {}-bit k={} Bloom) ===",
        WRITE_ONCE_MAX_RUNS, WRITE_ONCE_BLOOM_BITS_PER_KEY, WRITE_ONCE_BLOOM_K
    );
    println!(
        "Trace: {} | Layout: {} | Passes: {} ({} momentums)",
        args.trace_path.display(),
        args.wo_layout.label(),
        args.passes,
        args.passes * 20_000,
    );
    println!(
        "Engine: REAL integrated VersionedStore (RedbEngine + HeightLog + on-disk WriteOnceStore + HotStateCache + Stage-5 flusher)"
    );
    if sample_proc_io().is_some() {
        println!(
            "Telemetry: macOS proc_pid_rusage(RUSAGE_INFO_V4) active (WA_log = pwrite bytes, WA_dsk = physical SSD bytes incl. all compaction writes; OpenRSS/CurRSS/ProcPeakRSS measured per run)"
        );
    } else {
        println!(
            "Telemetry: FALLBACK file-size delta only (non-macOS or python3 unavailable; OS physical WA_dsk/DiskR/RSS unavailable)"
        );
    }

    let t_load = Instant::now();
    let dataset = load_trace(&args.trace_path)?;
    println!(
        "Loaded {} base records ({} ops, {:.2} MiB patch payload; early 10k: {} ops / {:.2} MiB, tip 10k: {} ops / {:.2} MiB; {} unique addrs, {} hot mutable keys, {} trace write-once keys) in {:.2}s",
        dataset.records.len(),
        dataset.early_ops + dataset.tip_ops,
        (dataset.early_logical_bytes + dataset.tip_logical_bytes) as f64 / (MIB as f64),
        dataset.early_ops,
        dataset.early_logical_bytes as f64 / (MIB as f64),
        dataset.tip_ops,
        dataset.tip_logical_bytes as f64 / (MIB as f64),
        dataset.real_addrs.len(),
        dataset.hot_keys.len(),
        dataset.trace_wo_keys.len(),
        t_load.elapsed().as_secs_f64()
    );

    if args.run_iso_wo {
        run_write_once_isolated(&dataset, &args.work_dir, &args.batches, args.passes)?;
    }
    if args.run_iso_hlog {
        run_height_log_isolated(&dataset, &args.work_dir, &args.batches)?;
    }

    let mut results: Vec<BenchRunResult> = Vec::new();
    let mut fixture_dirs: Vec<PathBuf> = Vec::new();

    println!(
        "\n=== REAL VersionedStore + WriteOnceStore Tip-Scale Replay Matrix ({} momentums, layout={}) ===",
        dataset.records.len() * args.passes,
        args.wo_layout.label(),
    );
    println!(
        "| Scale        | RedbKeys  | WOKeys     | Batch | AgeMs | HotM | RedM | All mom/s | Erl mom/s | Tip mom/s |  kv_ops/s | c_p50ms | c_p99ms | c_smms | rd_sms |  WA_log |  WA_dsk | RepHit | HotHit | Hot_ns |"
    );
    println!(
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"
    );

    let default_hot = *args.hot_caches_mib.last().unwrap_or(&512);
    let default_redb = *args.redb_caches_mib.last().unwrap_or(&256);
    let primary_max_age = Duration::from_millis(args.max_age_ms);

    for (scale_label, target_scale) in &args.scales {
        let plan = PreloadPlan::for_scale(*target_scale);
        let accounts = if plan.accounts > 0 {
            build_sorted_accounts(&dataset.real_addrs, plan.accounts)
        } else {
            Vec::new()
        };
        let fixture_dir = args
            .work_dir
            .join(format!("fixture_{scale_label}_{}", args.wo_layout.label()));
        let fixture_db = fixture_dir.join("state.db");
        let fixture_wo = fixture_dir.join(WRITE_ONCE_DIR_NAME);
        let fixture_ready =
            fixture_db.exists() && (plan.expected_wo_keys() == 0 || fixture_wo.exists());

        if fixture_ready {
            let db_sz = fs::metadata(&fixture_db)?.len();
            let wo_sz = dir_total_bytes(&fixture_wo);
            eprintln!(
                "[fixture] reusing {} ({} redb keys / {:.1} MiB + {} WO keys / {:.1} MiB)",
                fixture_dir.display(),
                plan.expected_redb_keys(),
                db_sz as f64 / (MIB as f64),
                plan.expected_wo_keys(),
                wo_sz as f64 / (MIB as f64),
            );
        } else {
            eprintln!(
                "[fixture] preloading {} ({} total = {} redb + {} WO, layout={})...",
                fixture_dir.display(),
                plan.expected_total_keys(),
                plan.expected_redb_keys(),
                plan.expected_wo_keys(),
                args.wo_layout.label(),
            );
            let sum = preload_partitioned_fixture(&fixture_dir, plan, &accounts, args.wo_layout)?;
            eprintln!(
                "[fixture] built {} ({} redb [{:.1} MiB] + {} WO [{:.1} MiB, {} runs: {}]) in {:.2}s ({:.0} keys/s)",
                fixture_dir.display(),
                sum.redb_keys,
                sum.redb_bytes as f64 / (MIB as f64),
                sum.wo_keys,
                sum.wo_bytes as f64 / (MIB as f64),
                sum.wo_runs,
                sum.wo_tiers,
                sum.elapsed.as_secs_f64(),
                (sum.redb_keys + sum.wo_keys) as f64 / sum.elapsed.as_secs_f64().max(1e-6),
            );
        }
        fixture_dirs.push(fixture_dir.clone());

        let is_tip = *target_scale == TIP_TOTAL_LIVE_KEYS;

        for &batch in &args.batches {
            let gkey = format!("{scale_label}_{}_b{batch}", args.wo_layout.label());
            for trial in 1..=args.repeats {
                let lbl = if args.repeats > 1 {
                    format!("{scale_label}_r{trial}")
                } else {
                    scale_label.clone()
                };
                let run_dir = args
                    .work_dir
                    .join(format!("run_{lbl}_{}_b{batch}", args.wo_layout.label()));
                let run_lookups = if trial == 1
                    && args.lookup_count > 0
                    && plan.expected_wo_keys() > 0
                    && (is_tip || args.lookup_all_scales)
                {
                    args.lookup_count
                } else {
                    0
                };
                let run_pre_lookups = if args.pre_lookup && run_lookups > 0 {
                    run_lookups
                } else {
                    0
                };
                let res = run_single_bench(
                    &dataset,
                    &fixture_dir,
                    &run_dir,
                    &lbl,
                    &gkey,
                    plan,
                    &accounts,
                    args.passes,
                    batch,
                    primary_max_age,
                    default_hot,
                    default_redb,
                    run_pre_lookups,
                    run_lookups,
                )?;
                print_result_row(&res);
                results.push(res);
            }
        }

        if args.run_cache_sweep && *target_scale >= 10_000_000 {
            let probe_batch = if args.batches.contains(&4096) {
                4096
            } else {
                args.batches[0]
            };
            for &hc in &args.hot_caches_mib {
                for &rc in &args.redb_caches_mib {
                    if hc == default_hot && rc == default_redb {
                        continue;
                    }
                    let gkey = format!("{scale_label}_b{probe_batch}_h{hc}_r{rc}");
                    let run_dir = args.work_dir.join(format!("run_{gkey}"));
                    let res = run_single_bench(
                        &dataset,
                        &fixture_dir,
                        &run_dir,
                        scale_label,
                        &gkey,
                        plan,
                        &accounts,
                        args.passes,
                        probe_batch,
                        primary_max_age,
                        hc,
                        rc,
                        0,
                        0,
                    )?;
                    print_result_row(&res);
                    results.push(res);
                }
            }
        }
    }

    // Strict per-column median summary across independent repeats (N29).
    print_per_column_medians(&results);

    // Detailed Telemetry & WriteOnceStore Resource Breakdown.
    println!("\n=== Detailed Telemetry & WriteOnceStore Breakdown ===");
    println!(
        "| Scale | Moms | Batch | AgeMs | HotM/RedM | Commits | c_max_ms | RedbRds | WO_Runs (i->max->f) | Final_Tiers | WO_Compacts (entries) | Bloom_MiB | Idx_MiB | WO_Disk (i + d MiB) | Redb_Disk (i + d MiB) | Hist_MiB | LogW_MiB | DiskW_MiB | DiskR_MiB | OpenRSS | CurRSS | ProcPeakRSS | Telemetry |"
    );
    println!(
        "|---|---:|---:|---:|---|---:|---:|---:|---|---|---|---:|---:|---|---|---:|---:|---:|---:|---:|---:|---:|---|"
    );
    for r in &results {
        println!(
            "| {} | {} | {} | {} | {}/{} | {} | {:.2} | {} | {}->{}->{} | {} | {} ({}) | {:.2} | {:.2} | {:.1} + {:.2} | {:.1} + {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {:.1} | {:.1} | {:.1} | {} |",
            r.scale_label,
            r.total_momentums,
            r.batch_size,
            r.max_age_ms,
            r.hot_cache_mib,
            r.redb_cache_mib,
            r.commits,
            r.commit_max_ms,
            r.snap_reads_total,
            r.wo_runs_initial,
            r.wo_runs_max,
            r.wo_runs_final,
            r.wo_final_tiers,
            r.wo_compactions,
            r.wo_compaction_entries,
            r.wo_bloom_mib,
            r.wo_index_mib,
            r.wo_disk_initial_mib,
            r.wo_disk_delta_mib,
            r.db_initial_mib,
            r.db_delta_mib,
            r.history_mib,
            r.os_logical_write_mib,
            r.os_disk_write_mib,
            r.os_disk_read_mib,
            r.open_rss_mib,
            r.cur_rss_mib,
            r.peak_rss_mib,
            if r.used_proc_rusage {
                "proc_rusage"
            } else {
                "file_delta_fallback"
            },
        );
    }

    // Mandatory Real WriteOnceStore Point-Lookup Table (pre- and post-replay).
    let mut probes: Vec<&WoLookupProbeResult> = Vec::new();
    for r in &results {
        if let Some(ref p) = r.pre_lookup_probe {
            probes.push(p);
        }
        if let Some(ref p) = r.lookup_probe {
            probes.push(p);
        }
    }
    if !probes.is_empty() {
        println!(
            "\n=== Real WriteOnceStore Point-Lookup Workload (via FrontierView::get, {}-bit k={} Bloom) ===",
            WRITE_ONCE_BLOOM_BITS_PER_KEY, WRITE_ONCE_BLOOM_K
        );
        println!(
            "| Scale | Phase | Batch | Runs (Tiers) | WO Entries | Pos N (blks) | Pos lookups/s | Pos p50/p95/p99 (us) | Pos DiskR MiB | Neg N | Neg lookups/s | Neg p50/p95/p99 (ns) | Neg DiskR MiB | Bloom FP/run | Bloom FP any | Recent OK |"
        );
        println!("|---|---|---:|---|---:|---|---:|---|---:|---:|---:|---|---:|---:|---:|---:|");
        for p in probes {
            println!(
                "| {} | {} | {} | {} ({}) | {} | {} ({}) | {:.0} | {:.2} / {:.2} / {:.2} | {:.2} | {} | {:.0} | {:.0} / {:.0} / {:.0} | {:.2} | {:.3}% | {:.3}% | {} |",
                p.scale_label,
                p.phase,
                p.batch_size,
                p.active_runs,
                p.tier_summary,
                p.wo_entries,
                p.pos_count,
                p.pos_block_body_count,
                p.pos_lookups_s,
                p.pos_p50_us,
                p.pos_p95_us,
                p.pos_p99_us,
                p.pos_disk_r_mib,
                p.neg_count,
                p.neg_lookups_s,
                p.neg_p50_ns,
                p.neg_p95_ns,
                p.neg_p99_ns,
                p.neg_disk_r_mib,
                p.bloom_fp_per_run_pct,
                p.bloom_fp_any_run_pct,
                p.recent_verified,
            );
        }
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
