//! Crash-safe, reorg-safe immutable sorted-run store (`WriteOnceStore`) for the 8 write-once
//! `NomState` key prefixes (`BASELINE_MANIFEST.md` §3.2).
//!
//! Layout under `<dir>/write_once/`:
//! - `run_<id:06>.dat`: immutable sorted run written atomically (`.tmp` -> `sync_data` -> `rename`
//!   -> `sync_dir`):
//!   - Header (`32B` LE): `b"ZNWORUN1" || run_id || min_height || max_height`.
//!   - Contiguous ~4 KiB sorted data blocks: records
//!     `(u16 key_len, u32 val_len, u8 op [0=Put, 1=Tombstone], key, val)` + trailing `u32` CRC-32C.
//!   - Sparse block index: `num_blocks: u64` + `(u64 offset, u32 block_len, u16 fk_len, fk)`.
//!   - Deterministic 14-bit/key Bloom filter (`k = 10`, Kirsch-Mitzenmacher double hashing,
//!     `~0.12%` FP/run): `num_bits: u64 || k: u8 || bits`.
//!   - Footer (`64B` LE): `block_index_offset || block_index_len || bloom_offset || bloom_len ||
//!     entry_count || num_blocks || level: u32 || footer_crc32c: u32 || b"ZNWOFTR1"`.
//!     `footer_crc32c` covers `header || block_index || bloom || footer[0..52]`.
//!
//! Runs that lie next to each other are merged, with single-pass Bloom construction (zero output
//! block rescan), by their size tier (`size_tier(n) = ilog2(n.max(1)) / 3`). A commit merges only
//! what is small ([`plan_commit`]), whatever the size of the store. The rest is done by a thread
//! ([`merge`]), which keeps the store at about [`WRITE_ONCE_USUAL_RUNS`] (`12`) runs. No commit
//! leaves more than [`WRITE_ONCE_MAX_RUNS`] (`32`): it waits for a merge first. The active
//! [`WriteOnceManifest`] is persisted atomically in `TableId::NomMeta` under
//! [`WO_MANIFEST_META_KEY`].

use std::cmp::Ordering as CmpOrdering;
use std::collections::{HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use zenon_common::atomic_view::AtomicView;
use zenon_common::sync::{Condvar, Mutex};

use self::merge::{Merge, MergeJob};
use crate::error::StoreError;
use crate::snap_file::sync_dir;

mod merge;

/// Key in `TableId::NomMeta` storing the committed [`WriteOnceManifest`].
pub const WO_MANIFEST_META_KEY: &[u8] = b"wo-manifest";
/// Subdirectory under the store root holding immutable sorted run files.
pub const WRITE_ONCE_DIR_NAME: &str = "write_once";
/// Contiguous same-tier compaction fanout for medium/large tiers (`tier >= 4`, `>= 4K` entries).
pub const WRITE_ONCE_FANOUT: usize = 4;
/// Contiguous same-tier compaction fanout for tiny tiers (`tier < 4`, `< 4K` entries).
const WRITE_ONCE_TINY_FANOUT: usize = 2;
/// Tier threshold separating tiny (`< 4096` entries) from medium/large tiers.
const WRITE_ONCE_TINY_TIER_LIMIT: u8 = 4;
/// Maximum valid logarithmic size tier (`u64::MAX.ilog2() / 3 == 21`).
pub const WRITE_ONCE_MAX_LEVEL: u8 = 21;
/// With more runs than this some are merged, also if no neighbours are of the same tier.
pub const WRITE_ONCE_USUAL_RUNS: usize = 12;
/// Hard upper bound on committed runs (prevents unbounded FDs / `EMFILE` forever). A commit that
/// would exceed it waits for a merge.
pub const WRITE_ONCE_MAX_RUNS: usize = 32;
/// How many bytes of older runs a commit writes again at most.
const COMMIT_MERGE_MAX_BYTES: u64 = 8 << 20;
/// How much of a run is written before it is synced. A commit that syncs its own files meanwhile
/// would have to wait for more.
const SYNC_EVERY_BYTES: usize = 32 << 20;
/// Bloom filter bits per key (`14` bits/key, `k = 10` -> `~0.12%` FP/run).
pub const WRITE_ONCE_BLOOM_BITS_PER_KEY: u64 = 14;
/// Bloom filter probe count (`k = 10`, optimal for `14` bits/key).
pub const WRITE_ONCE_BLOOM_K: u8 = 10;

const RUN_HEADER_MAGIC: [u8; 8] = *b"ZNWORUN1";
const RUN_FOOTER_MAGIC: [u8; 8] = *b"ZNWOFTR1";
const MANIFEST_MAGIC: [u8; 8] = *b"ZNWOMAN1";
const MANIFEST_VERSION: u32 = 1;
const MANIFEST_HEADER_LEN: usize = 24;
const MANIFEST_ENTRY_LEN: usize = 44;
const RUN_HEADER_LEN: usize = 32;
const RUN_FOOTER_LEN: usize = 64;
const RECORD_HEADER_LEN: usize = 7;
const CRC_LEN: usize = 4;
const BLOCK_TARGET_BYTES: usize = 4096;
const OP_PUT: u8 = 0;
const OP_TOMBSTONE: u8 = 1;

type RawEntry = (Vec<u8>, Option<Vec<u8>>);

/// Logarithmic factor-of-8 size tier for a run containing `entry_count` entries:
/// `0` = `1..=7`, `1` = `8..=63`, `2` = `64..=511`, `3` = `512..=4095`, `4` = `4K..32K`, ...
#[inline]
#[must_use]
pub const fn size_tier(entry_count: u64) -> u8 {
    let n = if entry_count == 0 { 1 } else { entry_count };
    (n.ilog2() / 3) as u8
}

// === Prefix classification ===

/// Returns `true` iff `key` belongs to one of the 8 write-once `NomState` prefixes:
/// `[0x01]`, `[0x05]`, `[0x09]`, `[0x03 || addr[20] || {0x01, 0x02, 0x06}]`,
/// `[0x04 || addr[20] || {0x04, 0x06}]`.
#[inline]
#[must_use]
pub fn is_write_once_key(key: &[u8]) -> bool {
    match key.first().copied() {
        Some(0x01 | 0x05 | 0x09) => true,
        Some(0x03) => key.len() >= 22 && matches!(key[21], 0x01 | 0x02 | 0x06),
        Some(0x04) => key.len() >= 22 && matches!(key[21], 0x04 | 0x06),
        _ => false,
    }
}

/// Conservative O(1) range-overlap test for `[start, end)` (empty `end` = unbounded).
///
/// Sound: never returns `false` if any `k` in `[start, end)` satisfies [`is_write_once_key`].
#[inline]
#[must_use]
pub fn range_may_overlap_write_once(start: &[u8], end: &[u8]) -> bool {
    if !end.is_empty() && start >= end {
        return false;
    }
    let lo_b = start.first().copied().unwrap_or(0);
    let hi_b = match end {
        [] => u8::MAX,
        [b] => match b.checked_sub(1) {
            Some(v) => v,
            None => return false,
        },
        [b, ..] => *b,
    };
    if lo_b > hi_b
        || ![0x01u8, 0x03, 0x04, 0x05, 0x09]
            .iter()
            .any(|p| (lo_b..=hi_b).contains(p))
    {
        return false;
    }
    if lo_b == hi_b
        && matches!(lo_b, 0x03 | 0x04)
        && start.len() >= 22
        && end.len() >= 22
        && start[..21] == end[..21]
    {
        let lo_sub = start[21];
        let hi_sub = if end.len() == 22 {
            match end[21].checked_sub(1) {
                Some(v) => v,
                None => return false,
            }
        } else {
            end[21]
        };
        if lo_sub > hi_sub {
            return false;
        }
        let subs: &[u8] = if lo_b == 0x03 {
            &[0x01, 0x02, 0x06]
        } else {
            &[0x04, 0x06]
        };
        return subs.iter().any(|s| (lo_sub..=hi_sub).contains(s));
    }
    true
}

// === Low-level helpers (CRC-32C, positional I/O, LE decode) ===

const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let (mut c, mut k) = (i as u32, 0);
        while k < 8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0x82F6_3B78
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

struct Crc32cHasher(u32);

impl Crc32cHasher {
    #[inline]
    fn new() -> Self {
        Self(!0u32)
    }
    #[inline]
    fn update(&mut self, data: &[u8]) {
        self.0 = data.iter().fold(self.0, |c, &b| {
            CRC32C_TABLE[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8)
        });
    }
    #[inline]
    fn finalize(self) -> u32 {
        !self.0
    }
    #[inline]
    fn checksum(data: &[u8]) -> u32 {
        let mut h = Self::new();
        h.update(data);
        h.finalize()
    }
}

#[inline]
fn ensure_corrupt(cond: bool, msg: &'static str) -> Result<(), StoreError> {
    if cond {
        Ok(())
    } else {
        Err(StoreError::corrupt(msg))
    }
}

fn pread_exact(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
    }
    #[cfg(windows)]
    {
        let mut done = 0;
        while done < buf.len() {
            let n = std::os::windows::fs::FileExt::seek_read(
                file,
                &mut buf[done..],
                offset + done as u64,
            )?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            done += n;
        }
        Ok(())
    }
}

#[inline]
fn u16_le(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
#[inline]
fn u32_le(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().expect("4B"))
}
#[inline]
fn u64_le(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().expect("8B"))
}

// === Deterministic 14-bit/key Bloom filter (`k = 10`) ===

#[inline]
fn bloom_hashes(key: &[u8]) -> (u64, u64) {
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

#[derive(Clone, Debug)]
struct BloomFilter {
    num_bits: u64,
    bits: Vec<u8>,
}

impl BloomFilter {
    fn new(entry_count: u64) -> Result<Self, StoreError> {
        let num_bytes_u64 = entry_count
            .saturating_mul(WRITE_ONCE_BLOOM_BITS_PER_KEY)
            .max(64)
            .div_ceil(8);
        let num_bytes = usize::try_from(num_bytes_u64)
            .map_err(|_| StoreError::InvalidArgument("bloom filter exceeds usize".into()))?;
        Ok(Self {
            num_bits: num_bytes_u64 * 8,
            bits: vec![0u8; num_bytes],
        })
    }

    #[inline]
    fn insert(&mut self, key: &[u8]) {
        let (h1, h2) = bloom_hashes(key);
        for i in 0..u64::from(WRITE_ONCE_BLOOM_K) {
            let bit = (h1.wrapping_add(i.wrapping_mul(h2)) % self.num_bits) as usize;
            self.bits[bit >> 3] |= 1u8 << (bit & 7);
        }
    }

    #[inline]
    fn may_contain(&self, key: &[u8]) -> bool {
        let (h1, h2) = bloom_hashes(key);
        for i in 0..u64::from(WRITE_ONCE_BLOOM_K) {
            let bit = (h1.wrapping_add(i.wrapping_mul(h2)) % self.num_bits) as usize;
            if self.bits[bit >> 3] & (1u8 << (bit & 7)) == 0 {
                return false;
            }
        }
        true
    }

    /// Writes the filter as it is: a copy of a large one would take as much memory again.
    fn write(
        &self,
        put: &mut impl FnMut(&[u8]) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        put(&self.num_bits.to_le_bytes())?;
        put(&[WRITE_ONCE_BLOOM_K])?;
        put(&self.bits)
    }

    fn decode(bytes: &[u8]) -> Result<Self, StoreError> {
        ensure_corrupt(bytes.len() >= 9, "write_once bloom truncated")?;
        let (num_bits, k) = (u64_le(bytes, 0), bytes[8]);
        ensure_corrupt(
            num_bits > 0 && num_bits.is_multiple_of(8) && k == WRITE_ONCE_BLOOM_K,
            "write_once bloom bad header",
        )?;
        let expected = usize::try_from(num_bits / 8)
            .map_err(|_| StoreError::corrupt("write_once bloom overflow"))?;
        ensure_corrupt(
            bytes.len() - 9 == expected,
            "write_once bloom length mismatch",
        )?;
        Ok(Self {
            num_bits,
            bits: bytes[9..].to_vec(),
        })
    }
}

// === Flat-arena sparse block index ===

#[derive(Clone, Copy, Debug)]
struct IndexSlot {
    offset: u64,
    block_len: u32,
    key_start: u32,
}

#[derive(Clone, Debug, Default)]
struct SparseIndex {
    keys: Vec<u8>,
    slots: Vec<IndexSlot>,
}

impl SparseIndex {
    /// One with room for what a merge of `runs` needs, and a little more. It would grow by copies
    /// of its own size otherwise, and the memory of those stays with the process.
    fn for_merge(runs: &[Arc<RunReader>]) -> Self {
        let room = |n: usize| n + n / 32;
        Self {
            keys: Vec::with_capacity(room(runs.iter().map(|r| r.index.keys.len()).sum())),
            slots: Vec::with_capacity(room(runs.iter().map(|r| r.index.slots.len()).sum())),
        }
    }

    fn push(&mut self, offset: u64, block_len: u32, first_key: &[u8]) -> Result<(), StoreError> {
        let key_start = u32::try_from(self.keys.len())
            .map_err(|_| StoreError::InvalidArgument("sparse index exceeds 4 GiB".into()))?;
        if first_key.len() > usize::from(u16::MAX) {
            return Err(StoreError::InvalidArgument(
                "write_once key exceeds u16::MAX".into(),
            ));
        }
        self.keys.extend_from_slice(first_key);
        self.slots.push(IndexSlot {
            offset,
            block_len,
            key_start,
        });
        Ok(())
    }

    /// How many bytes [`Self::write`] writes.
    fn encoded_len(&self) -> u64 {
        (8 + self.slots.len() * 14 + self.keys.len()) as u64
    }

    #[inline]
    fn first_key(&self, idx: usize) -> &[u8] {
        let start = self.slots[idx].key_start as usize;
        let end = self
            .slots
            .get(idx + 1)
            .map_or(self.keys.len(), |s| s.key_start as usize);
        &self.keys[start..end]
    }

    fn partition_point(&self, mut pred: impl FnMut(&[u8]) -> bool) -> usize {
        let (mut lo, mut hi) = (0usize, self.slots.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if pred(self.first_key(mid)) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    fn write(
        &self,
        put: &mut impl FnMut(&[u8]) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        put(&(self.slots.len() as u64).to_le_bytes())?;
        for (i, s) in self.slots.iter().enumerate() {
            let fk = self.first_key(i);
            put(&s.offset.to_le_bytes())?;
            put(&s.block_len.to_le_bytes())?;
            put(&(fk.len() as u16).to_le_bytes())?;
            put(fk)?;
        }
        Ok(())
    }

    fn decode(bytes: &[u8], expected_blocks: u64, data_end: u64) -> Result<Self, StoreError> {
        ensure_corrupt(bytes.len() >= 8, "write_once index truncated")?;
        let num_blocks = u64_le(bytes, 0);
        ensure_corrupt(
            num_blocks > 0 && num_blocks == expected_blocks,
            "write_once index count mismatch",
        )?;
        let cap = usize::try_from(num_blocks)
            .map_err(|_| StoreError::corrupt("write_once index count overflow"))?;
        ensure_corrupt(cap <= (bytes.len() - 8) / 14, "write_once index truncated")?;
        let mut idx = Self {
            keys: Vec::with_capacity(bytes.len().saturating_sub(8 + cap * 14)),
            slots: Vec::with_capacity(cap),
        };
        let (mut pos, mut prev_end) = (8usize, RUN_HEADER_LEN as u64);
        for i in 0..cap {
            ensure_corrupt(pos + 14 <= bytes.len(), "write_once index entry truncated")?;
            let (offset, block_len, fk_len) = (
                u64_le(bytes, pos),
                u32_le(bytes, pos + 8),
                usize::from(u16_le(bytes, pos + 12)),
            );
            pos += 14;
            ensure_corrupt(
                pos + fk_len <= bytes.len(),
                "write_once index key truncated",
            )?;
            ensure_corrupt(
                block_len as usize >= RECORD_HEADER_LEN + CRC_LEN,
                "write_once block too small",
            )?;
            let block_end = offset
                .checked_add(u64::from(block_len))
                .ok_or_else(|| StoreError::corrupt("write_once block offset overflow"))?;
            ensure_corrupt(
                offset >= prev_end && block_end <= data_end,
                "write_once block range invalid",
            )?;
            prev_end = block_end;
            let fk = &bytes[pos..pos + fk_len];
            pos += fk_len;
            ensure_corrupt(
                i == 0 || idx.first_key(i - 1) < fk,
                "write_once index not ascending",
            )?;
            idx.push(offset, block_len, fk)
                .map_err(|e| StoreError::corrupt(e.to_string()))?;
        }
        ensure_corrupt(pos == bytes.len(), "write_once index trailing bytes")?;
        Ok(idx)
    }

    #[inline]
    fn ram_bytes(&self) -> usize {
        self.keys.len() + self.slots.len() * std::mem::size_of::<IndexSlot>()
    }
}

// === Manifest ===

/// Metadata describing one committed immutable sorted run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunMeta {
    pub run_id: u64,
    pub level: u8,
    pub min_height: u64,
    pub max_height: u64,
    pub entry_count: u64,
    pub file_len: u64,
}

/// Committed manifest persisted under [`WO_MANIFEST_META_KEY`] in `TableId::NomMeta`.
///
/// `runs` is ordered strictly newest (`0`) to oldest (`len - 1`) in data recency.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteOnceManifest {
    pub version: u32,
    pub next_run_id: u64,
    pub runs: Vec<RunMeta>,
}

impl WriteOnceManifest {
    #[must_use]
    pub fn empty() -> Self {
        Self {
            version: MANIFEST_VERSION,
            next_run_id: 1,
            runs: Vec::new(),
        }
    }

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out =
            Vec::with_capacity(MANIFEST_HEADER_LEN + self.runs.len() * MANIFEST_ENTRY_LEN + 4);
        out.extend_from_slice(&MANIFEST_MAGIC);
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.next_run_id.to_le_bytes());
        out.extend_from_slice(&(self.runs.len() as u32).to_le_bytes());
        for r in &self.runs {
            out.extend_from_slice(&r.run_id.to_le_bytes());
            out.push(r.level);
            out.extend_from_slice(&[0u8; 3]);
            out.extend_from_slice(&r.min_height.to_le_bytes());
            out.extend_from_slice(&r.max_height.to_le_bytes());
            out.extend_from_slice(&r.entry_count.to_le_bytes());
            out.extend_from_slice(&r.file_len.to_le_bytes());
        }
        out.extend_from_slice(&Crc32cHasher::checksum(&out).to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StoreError> {
        ensure_corrupt(
            bytes.len() >= MANIFEST_HEADER_LEN + 4 && bytes[..8] == MANIFEST_MAGIC,
            "write_once manifest bad header",
        )?;
        let version = u32_le(bytes, 8);
        ensure_corrupt(
            version == MANIFEST_VERSION,
            "write_once manifest unsupported version",
        )?;
        let (next_run_id, num_runs) = (u64_le(bytes, 12), u32_le(bytes, 20) as usize);
        let expected_len = num_runs
            .checked_mul(MANIFEST_ENTRY_LEN)
            .and_then(|n| n.checked_add(MANIFEST_HEADER_LEN + 4))
            .ok_or_else(|| StoreError::corrupt("write_once manifest length overflow"))?;
        ensure_corrupt(
            bytes.len() == expected_len,
            "write_once manifest length mismatch",
        )?;
        ensure_corrupt(
            u32_le(bytes, bytes.len() - 4) == Crc32cHasher::checksum(&bytes[..bytes.len() - 4]),
            "write_once manifest crc32c mismatch",
        )?;
        let mut runs = Vec::with_capacity(num_runs);
        let mut seen_ids = HashSet::with_capacity(num_runs);
        let mut pos = MANIFEST_HEADER_LEN;
        let min_len = (RUN_HEADER_LEN + RUN_FOOTER_LEN) as u64;
        for _ in 0..num_runs {
            let run_id = u64_le(bytes, pos);
            let level = bytes[pos + 8];
            ensure_corrupt(
                bytes[pos + 9..pos + 12] == [0, 0, 0],
                "write_once manifest reserved non-zero",
            )?;
            let meta = RunMeta {
                run_id,
                level,
                min_height: u64_le(bytes, pos + 12),
                max_height: u64_le(bytes, pos + 20),
                entry_count: u64_le(bytes, pos + 28),
                file_len: u64_le(bytes, pos + 36),
            };
            pos += MANIFEST_ENTRY_LEN;
            ensure_corrupt(
                meta.level <= WRITE_ONCE_MAX_LEVEL
                    && meta.entry_count > 0
                    && meta.level == size_tier(meta.entry_count)
                    && meta.run_id < next_run_id
                    && meta.file_len >= min_len
                    && seen_ids.insert(meta.run_id),
                "write_once manifest invalid run meta",
            )?;
            runs.push(meta);
        }
        Ok(Self {
            version,
            next_run_id,
            runs,
        })
    }
}

// === Immutable run storage, reader & block codecs ===

struct FileRunStorage {
    file: Option<File>,
    path: PathBuf,
    unlink_on_drop: AtomicBool,
}

impl Drop for FileRunStorage {
    fn drop(&mut self) {
        drop(self.file.take());
        if self.unlink_on_drop.load(Ordering::Acquire) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

enum RunStorage {
    File(FileRunStorage),
    Memory(Vec<u8>),
}

impl RunStorage {
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> Result<(), StoreError> {
        match self {
            Self::File(f) => {
                let file = f
                    .file
                    .as_ref()
                    .ok_or_else(|| StoreError::corrupt("write_once file closed"))?;
                pread_exact(file, buf, offset).map_err(|e| {
                    if e.kind() == io::ErrorKind::UnexpectedEof {
                        StoreError::corrupt("write_once truncated read")
                    } else {
                        StoreError::Io(e)
                    }
                })
            }
            Self::Memory(data) => {
                let s = usize::try_from(offset)
                    .map_err(|_| StoreError::corrupt("write_once offset overflow"))?;
                let e = s
                    .checked_add(buf.len())
                    .ok_or_else(|| StoreError::corrupt("write_once slice overflow"))?;
                ensure_corrupt(e <= data.len(), "write_once memory read out of bounds")?;
                buf.copy_from_slice(&data[s..e]);
                Ok(())
            }
        }
    }

    fn set_unlink_on_drop(&self, unlink: bool) {
        if let Self::File(f) = self {
            f.unlink_on_drop.store(unlink, Ordering::Release);
        }
    }
}

struct RunReader {
    meta: RunMeta,
    storage: RunStorage,
    index: SparseIndex,
    bloom: BloomFilter,
}

impl RunReader {
    fn open_file(path: PathBuf, meta: RunMeta) -> Result<Self, StoreError> {
        let file = File::open(&path).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                StoreError::corrupt(format!("write_once run {} missing", meta.run_id))
            } else {
                StoreError::Io(e)
            }
        })?;
        let actual_len = file.metadata()?.len();
        ensure_corrupt(
            actual_len == meta.file_len,
            "write_once run file_len mismatch",
        )?;
        let storage = RunStorage::File(FileRunStorage {
            file: Some(file),
            path,
            unlink_on_drop: AtomicBool::new(false),
        });
        Self::open_storage(storage, meta, actual_len)
    }

    fn open_storage(storage: RunStorage, meta: RunMeta, len: u64) -> Result<Self, StoreError> {
        ensure_corrupt(
            len >= (RUN_HEADER_LEN + RUN_FOOTER_LEN) as u64 && len == meta.file_len,
            "write_once bad len",
        )?;
        let mut header = [0u8; RUN_HEADER_LEN];
        storage.read_exact_at(&mut header, 0)?;
        ensure_corrupt(
            header[..8] == RUN_HEADER_MAGIC
                && u64_le(&header, 8) == meta.run_id
                && u64_le(&header, 16) == meta.min_height
                && u64_le(&header, 24) == meta.max_height,
            "write_once run header mismatch",
        )?;

        let footer_off = len - RUN_FOOTER_LEN as u64;
        let mut footer = [0u8; RUN_FOOTER_LEN];
        storage.read_exact_at(&mut footer, footer_off)?;
        let (idx_off, idx_len) = (u64_le(&footer, 0), u64_le(&footer, 8));
        let (bloom_off, bloom_len) = (u64_le(&footer, 16), u64_le(&footer, 24));
        let (entry_count, num_blocks) = (u64_le(&footer, 32), u64_le(&footer, 40));
        let (level, want_crc) = (u32_le(&footer, 48), u32_le(&footer, 52));
        ensure_corrupt(
            footer[56..64] == RUN_FOOTER_MAGIC
                && entry_count > 0
                && num_blocks > 0
                && entry_count == meta.entry_count
                && level == u32::from(meta.level),
            "write_once run footer mismatch",
        )?;
        let idx_end = idx_off
            .checked_add(idx_len)
            .ok_or_else(|| StoreError::corrupt("idx overflow"))?;
        let bloom_end = bloom_off
            .checked_add(bloom_len)
            .ok_or_else(|| StoreError::corrupt("bloom overflow"))?;
        ensure_corrupt(
            idx_off >= RUN_HEADER_LEN as u64 && idx_end == bloom_off && bloom_end == footer_off,
            "write_once section offsets invalid",
        )?;
        let mut idx_bytes =
            vec![0u8; usize::try_from(idx_len).map_err(|_| StoreError::corrupt("idx len"))?];
        let mut bloom_bytes =
            vec![0u8; usize::try_from(bloom_len).map_err(|_| StoreError::corrupt("bloom len"))?];
        storage.read_exact_at(&mut idx_bytes, idx_off)?;
        storage.read_exact_at(&mut bloom_bytes, bloom_off)?;

        let mut crc = Crc32cHasher::new();
        crc.update(&header);
        crc.update(&idx_bytes);
        crc.update(&bloom_bytes);
        crc.update(&footer[..52]);
        ensure_corrupt(
            crc.finalize() == want_crc,
            "write_once footer crc32c mismatch",
        )?;

        let index = SparseIndex::decode(&idx_bytes, num_blocks, idx_off)?;
        let bloom = BloomFilter::decode(&bloom_bytes)?;
        Ok(Self {
            meta,
            storage,
            index,
            bloom,
        })
    }

    fn read_block(&self, block_idx: usize) -> Result<Vec<RawEntry>, StoreError> {
        let slot = self.index.slots[block_idx];
        let mut buf = vec![0u8; slot.block_len as usize];
        self.storage.read_exact_at(&mut buf, slot.offset)?;
        decode_checked_block(&buf, self.index.first_key(block_idx))
    }

    fn get(&self, key: &[u8]) -> Result<Option<Option<Vec<u8>>>, StoreError> {
        if !self.bloom.may_contain(key) {
            return Ok(None);
        }
        let pp = self.index.partition_point(|fk| fk <= key);
        if pp == 0 {
            return Ok(None);
        }
        let slot = self.index.slots[pp - 1];
        let mut buf = vec![0u8; slot.block_len as usize];
        self.storage.read_exact_at(&mut buf, slot.offset)?;
        search_checked_block(&buf, self.index.first_key(pp - 1), key)
    }

    fn ram_usage_bytes(&self) -> (usize, usize) {
        (self.bloom.bits.len(), self.index.ram_bytes())
    }
}

fn verify_block_crc(buf: &[u8]) -> Result<&[u8], StoreError> {
    ensure_corrupt(
        buf.len() >= RECORD_HEADER_LEN + CRC_LEN,
        "write_once data block too short",
    )?;
    let payload = &buf[..buf.len() - CRC_LEN];
    ensure_corrupt(
        Crc32cHasher::checksum(payload) == u32_le(buf, payload.len()),
        "write_once data block crc32c mismatch",
    )?;
    Ok(payload)
}

type ParsedRecord<'a> = (usize, &'a [u8], Option<&'a [u8]>);

fn parse_record_at(payload: &[u8], pos: usize) -> Result<ParsedRecord<'_>, StoreError> {
    ensure_corrupt(
        pos + RECORD_HEADER_LEN <= payload.len(),
        "write_once record header truncated",
    )?;
    let (klen, vlen, op) = (
        usize::from(u16_le(payload, pos)),
        u32_le(payload, pos + 2) as usize,
        payload[pos + 6],
    );
    let v_start = (pos + RECORD_HEADER_LEN)
        .checked_add(klen)
        .ok_or_else(|| StoreError::corrupt("write_once key_len overflow"))?;
    let next_pos = v_start
        .checked_add(vlen)
        .ok_or_else(|| StoreError::corrupt("write_once val_len overflow"))?;
    ensure_corrupt(next_pos <= payload.len(), "write_once record truncated")?;
    let key = &payload[pos + RECORD_HEADER_LEN..v_start];
    let val = match op {
        OP_PUT => Some(&payload[v_start..next_pos]),
        OP_TOMBSTONE => {
            ensure_corrupt(vlen == 0, "write_once tombstone non-empty value")?;
            None
        }
        _ => return Err(StoreError::corrupt("write_once invalid record op")),
    };
    Ok((next_pos, key, val))
}

fn decode_checked_block(buf: &[u8], expected_first: &[u8]) -> Result<Vec<RawEntry>, StoreError> {
    let payload = verify_block_crc(buf)?;
    let (mut out, mut pos, mut prev) = (Vec::new(), 0usize, None::<&[u8]>);
    while pos < payload.len() {
        let (next_pos, k, v) = parse_record_at(payload, pos)?;
        match prev {
            Some(p) => ensure_corrupt(p < k, "write_once block keys not ascending")?,
            None => ensure_corrupt(k == expected_first, "write_once block first_key mismatch")?,
        }
        prev = Some(k);
        out.push((k.to_vec(), v.map(<[u8]>::to_vec)));
        pos = next_pos;
    }
    ensure_corrupt(!out.is_empty(), "write_once empty block")?;
    Ok(out)
}

fn search_checked_block(
    buf: &[u8],
    expected_first: &[u8],
    target: &[u8],
) -> Result<Option<Option<Vec<u8>>>, StoreError> {
    let payload = verify_block_crc(buf)?;
    let (mut pos, mut first) = (0usize, true);
    while pos < payload.len() {
        let (next_pos, k, v) = parse_record_at(payload, pos)?;
        if first {
            ensure_corrupt(k == expected_first, "write_once block first_key mismatch")?;
            first = false;
        }
        match k.cmp(target) {
            CmpOrdering::Equal => return Ok(Some(v.map(<[u8]>::to_vec))),
            CmpOrdering::Greater => return Ok(None),
            CmpOrdering::Less => pos = next_pos,
        }
    }
    Ok(None)
}

// === Streaming run builder (disk & memory, single-pass Bloom) ===

struct TmpFileGuard {
    path: PathBuf,
    armed: bool,
}

impl Drop for TmpFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

enum RunSink {
    File {
        writer: BufWriter<File>,
        tmp_guard: TmpFileGuard,
        final_path: PathBuf,
        dir: PathBuf,
        unsynced: usize,
    },
    Memory(Vec<u8>),
}

impl RunSink {
    fn write_all(&mut self, bytes: &[u8]) -> Result<(), StoreError> {
        match self {
            Self::File {
                writer, unsynced, ..
            } => {
                writer.write_all(bytes)?;
                *unsynced += bytes.len();
                if *unsynced >= SYNC_EVERY_BYTES {
                    writer.flush()?;
                    writer.get_ref().sync_data()?;
                    *unsynced = 0;
                }
            }
            Self::Memory(buf) => buf.extend_from_slice(bytes),
        }
        Ok(())
    }

    fn populate_bloom_from_blocks(
        &mut self,
        index: &SparseIndex,
        bloom: &mut BloomFilter,
    ) -> Result<(), StoreError> {
        let insert_block = |raw: &[u8], bloom: &mut BloomFilter| -> Result<(), StoreError> {
            let payload = verify_block_crc(raw)?;
            let mut pos = 0usize;
            while pos < payload.len() {
                let (next_pos, k, _) = parse_record_at(payload, pos)?;
                bloom.insert(k);
                pos = next_pos;
            }
            Ok(())
        };
        match self {
            Self::File {
                writer, tmp_guard, ..
            } => {
                writer.flush()?;
                let reader = File::open(&tmp_guard.path)?;
                let mut block_buf = Vec::new();
                for slot in &index.slots {
                    block_buf.resize(slot.block_len as usize, 0);
                    pread_exact(&reader, &mut block_buf, slot.offset)?;
                    insert_block(&block_buf, bloom)?;
                }
            }
            Self::Memory(buf) => {
                for slot in &index.slots {
                    let s = slot.offset as usize;
                    insert_block(&buf[s..s + slot.block_len as usize], bloom)?;
                }
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<RunStorage, StoreError> {
        match self {
            Self::File {
                writer,
                mut tmp_guard,
                final_path,
                dir,
                ..
            } => {
                let file = writer.into_inner().map_err(|e| StoreError::Io(e.into()))?;
                file.sync_data()?;
                drop(file);
                fs::rename(&tmp_guard.path, &final_path)?;
                tmp_guard.armed = false;
                sync_dir(&dir)?;
                Ok(RunStorage::File(FileRunStorage {
                    file: Some(File::open(&final_path)?),
                    path: final_path,
                    unlink_on_drop: AtomicBool::new(false),
                }))
            }
            Self::Memory(buf) => Ok(RunStorage::Memory(buf)),
        }
    }
}

fn run_file_name(run_id: u64) -> String {
    format!("run_{run_id:06}.dat")
}

struct RunBuildSpec<'a> {
    dir: Option<&'a Path>,
    run_id: u64,
    min_height: u64,
    max_height: u64,
    /// Upper-bound entry count for single-pass Bloom preallocation (`None` -> block rescan fallback).
    bloom_capacity: Option<u64>,
    /// Empty, with the room it needs if that is known.
    index: SparseIndex,
    #[cfg(test)]
    rescan_counter: Option<&'a AtomicU64>,
}

fn flush_data_block(
    sink: &mut RunSink,
    off: &mut u64,
    idx: &mut SparseIndex,
    buf: &mut Vec<u8>,
    fk: &mut Vec<u8>,
) -> Result<(), StoreError> {
    buf.extend_from_slice(&Crc32cHasher::checksum(buf).to_le_bytes());
    let len = u32::try_from(buf.len())
        .map_err(|_| StoreError::InvalidArgument("write_once block exceeds 4 GiB".into()))?;
    sink.write_all(buf)?;
    idx.push(*off, len, fk)?;
    *off = off
        .checked_add(u64::from(len))
        .ok_or_else(|| StoreError::InvalidArgument("offset overflow".into()))?;
    buf.clear();
    fk.clear();
    Ok(())
}

fn build_run_streaming<I>(spec: RunBuildSpec<'_>, iter: I) -> Result<Option<RunReader>, StoreError>
where
    I: Iterator<Item = Result<RawEntry, StoreError>>,
{
    let RunBuildSpec {
        dir,
        run_id,
        min_height,
        max_height,
        bloom_capacity,
        mut index,
        #[cfg(test)]
        rescan_counter,
    } = spec;
    let mut header = [0u8; RUN_HEADER_LEN];
    header[..8].copy_from_slice(&RUN_HEADER_MAGIC);
    header[8..16].copy_from_slice(&run_id.to_le_bytes());
    header[16..24].copy_from_slice(&min_height.to_le_bytes());
    header[24..32].copy_from_slice(&max_height.to_le_bytes());

    let mut sink = match dir {
        Some(d) => {
            let tmp_path = d.join(format!("run_{run_id:06}.tmp"));
            let file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp_path)?;
            RunSink::File {
                writer: BufWriter::with_capacity(256 * 1024, file),
                tmp_guard: TmpFileGuard {
                    path: tmp_path,
                    armed: true,
                },
                final_path: d.join(run_file_name(run_id)),
                dir: d.to_path_buf(),
                unsynced: 0,
            }
        }
        None => RunSink::Memory(Vec::with_capacity(4096)),
    };

    sink.write_all(&header)?;
    let mut offset = RUN_HEADER_LEN as u64;
    let mut single_pass_bloom = match bloom_capacity {
        Some(n) if n > 0 => Some(BloomFilter::new(n)?),
        _ => None,
    };
    let (mut block_buf, mut block_fk) = (Vec::with_capacity(BLOCK_TARGET_BYTES + 256), Vec::new());
    let (mut prev_key, mut entry_count) = (None::<Vec<u8>>, 0u64);

    for item in iter {
        let (key, val) = item?;
        let klen = u16::try_from(key.len())
            .map_err(|_| StoreError::InvalidArgument("write_once key exceeds u16::MAX".into()))?;
        let (op, v_slice) = match val.as_deref() {
            Some(v) => (OP_PUT, v),
            None => (OP_TOMBSTONE, &[][..]),
        };
        let vlen = u32::try_from(v_slice.len())
            .map_err(|_| StoreError::InvalidArgument("write_once val exceeds u32::MAX".into()))?;
        if prev_key.as_deref().is_some_and(|p| p >= key.as_slice()) {
            return Err(StoreError::InvalidArgument(
                "write_once run requires strictly ascending unique keys".into(),
            ));
        }
        if let Some(ref mut bloom) = single_pass_bloom {
            bloom.insert(&key);
        }
        if block_buf.is_empty() {
            block_fk.extend_from_slice(&key);
        }
        block_buf.extend_from_slice(&klen.to_le_bytes());
        block_buf.extend_from_slice(&vlen.to_le_bytes());
        block_buf.push(op);
        block_buf.extend_from_slice(&key);
        block_buf.extend_from_slice(v_slice);
        prev_key = Some(key);
        entry_count += 1;
        if block_buf.len() >= BLOCK_TARGET_BYTES {
            flush_data_block(
                &mut sink,
                &mut offset,
                &mut index,
                &mut block_buf,
                &mut block_fk,
            )?;
        }
    }

    if entry_count == 0 {
        return Ok(None);
    }
    if !block_buf.is_empty() {
        flush_data_block(
            &mut sink,
            &mut offset,
            &mut index,
            &mut block_buf,
            &mut block_fk,
        )?;
    }

    // N30: Whenever `bloom_capacity` is an upper bound (`>= entry_count`), reuse the single-pass
    // Bloom filter directly without re-reading output blocks.
    let bloom = match (single_pass_bloom, bloom_capacity) {
        (Some(b), Some(cap)) if entry_count <= cap => b,
        _ => {
            #[cfg(test)]
            if let Some(counter) = rescan_counter {
                counter.fetch_add(1, Ordering::Relaxed);
            }
            let mut b = BloomFilter::new(entry_count)?;
            sink.populate_bloom_from_blocks(&index, &mut b)?;
            b
        }
    };

    let level = size_tier(entry_count);
    let mut crc = Crc32cHasher::new();
    crc.update(&header);
    let (idx_off, mut end) = (offset, offset);
    let mut put = |bytes: &[u8]| {
        end += bytes.len() as u64;
        crc.update(bytes);
        sink.write_all(bytes)
    };
    index.write(&mut put)?;
    let bloom_off = idx_off + index.encoded_len();
    bloom.write(&mut put)?;
    let file_len = end + RUN_FOOTER_LEN as u64;

    let mut footer = [0u8; RUN_FOOTER_LEN];
    footer[0..8].copy_from_slice(&idx_off.to_le_bytes());
    footer[8..16].copy_from_slice(&(bloom_off - idx_off).to_le_bytes());
    footer[16..24].copy_from_slice(&bloom_off.to_le_bytes());
    footer[24..32].copy_from_slice(&(end - bloom_off).to_le_bytes());
    footer[32..40].copy_from_slice(&entry_count.to_le_bytes());
    footer[40..48].copy_from_slice(&(index.slots.len() as u64).to_le_bytes());
    footer[48..52].copy_from_slice(&u32::from(level).to_le_bytes());
    crc.update(&footer[..52]);
    footer[52..56].copy_from_slice(&crc.finalize().to_le_bytes());
    footer[56..64].copy_from_slice(&RUN_FOOTER_MAGIC);
    sink.write_all(&footer)?;
    let storage = sink.finish()?;

    Ok(Some(RunReader {
        meta: RunMeta {
            run_id,
            level,
            min_height,
            max_height,
            entry_count,
            file_len,
        },
        storage,
        index,
        bloom,
    }))
}

// === Single-run cursor & unified bidirectional K-way merge ===

struct RunRangeCursor {
    run: Arc<RunReader>,
    start: Vec<u8>,
    end: Vec<u8>,
    front_block: usize,
    back_block: usize,
    exhausted: bool,
    front_buf: VecDeque<RawEntry>,
    back_buf: VecDeque<RawEntry>,
}

impl RunRangeCursor {
    fn new(run: Arc<RunReader>, start: &[u8], end: &[u8]) -> Self {
        let mut cur = Self {
            run: Arc::clone(&run),
            start: start.to_vec(),
            end: end.to_vec(),
            front_block: 0,
            back_block: 0,
            exhausted: true,
            front_buf: VecDeque::new(),
            back_buf: VecDeque::new(),
        };
        if run.index.slots.is_empty() || (!end.is_empty() && start >= end) {
            return cur;
        }
        let first = run
            .index
            .partition_point(|fk| fk <= start)
            .saturating_sub(1);
        let last = if end.is_empty() {
            run.index.slots.len() - 1
        } else {
            let pp = run.index.partition_point(|fk| fk < end);
            if pp == 0 {
                return cur;
            }
            pp - 1
        };
        if first <= last {
            cur.front_block = first;
            cur.back_block = last;
            cur.exhausted = false;
        }
        cur
    }

    fn load_filtered(&self, block_idx: usize) -> Result<VecDeque<RawEntry>, StoreError> {
        let entries = self.run.read_block(block_idx)?;
        Ok(entries
            .into_iter()
            .filter(|(k, _)| {
                k.as_slice() >= self.start.as_slice()
                    && (self.end.is_empty() || k.as_slice() < self.end.as_slice())
            })
            .collect())
    }

    fn next_step(&mut self, forward: bool) -> Option<Result<RawEntry, StoreError>> {
        let primary = if forward {
            self.front_buf.pop_front()
        } else {
            self.back_buf.pop_back()
        };
        if let Some(item) = primary {
            return Some(Ok(item));
        }
        while !self.exhausted {
            let blk = if forward {
                self.front_block
            } else {
                self.back_block
            };
            if self.front_block == self.back_block {
                self.exhausted = true;
            } else if forward {
                self.front_block += 1;
            } else {
                self.back_block -= 1;
            }
            match self.load_filtered(blk) {
                Ok(buf) => {
                    let target = if forward {
                        &mut self.front_buf
                    } else {
                        &mut self.back_buf
                    };
                    *target = buf;
                    if let Some(item) = if forward {
                        target.pop_front()
                    } else {
                        target.pop_back()
                    } {
                        return Some(Ok(item));
                    }
                }
                Err(e) => {
                    self.exhausted = true;
                    return Some(Err(e));
                }
            }
        }
        let spill = if forward {
            self.back_buf.pop_front()
        } else {
            self.front_buf.pop_back()
        };
        spill.map(Ok)
    }
}

enum MergeSource {
    Mem(VecDeque<RawEntry>),
    Run(RunRangeCursor),
}

struct PeekableSource {
    src: MergeSource,
    front: Option<RawEntry>,
    back: Option<RawEntry>,
}

impl PeekableSource {
    fn from_run(run: Arc<RunReader>, start: &[u8], end: &[u8]) -> Self {
        Self {
            src: MergeSource::Run(RunRangeCursor::new(run, start, end)),
            front: None,
            back: None,
        }
    }

    fn from_mem(entries: Vec<RawEntry>) -> Self {
        Self {
            src: MergeSource::Mem(entries.into()),
            front: None,
            back: None,
        }
    }

    fn ensure_end(&mut self, forward: bool) -> Result<(), StoreError> {
        let is_empty = if forward {
            self.front.is_none()
        } else {
            self.back.is_none()
        };
        if is_empty {
            let pulled = match &mut self.src {
                MergeSource::Mem(q) => (if forward { q.pop_front() } else { q.pop_back() }).map(Ok),
                MergeSource::Run(c) => c.next_step(forward),
            };
            let next_item = match pulled {
                Some(Ok(item)) => Some(item),
                Some(Err(e)) => return Err(e),
                None => {
                    if forward {
                        self.back.take()
                    } else {
                        self.front.take()
                    }
                }
            };
            if forward {
                self.front = next_item;
            } else {
                self.back = next_item;
            }
        }
        Ok(())
    }

    fn peek_key(&self, forward: bool) -> Option<&[u8]> {
        let slot = if forward {
            self.front.as_ref()
        } else {
            self.back.as_ref()
        };
        slot.map(|(k, _)| k.as_slice())
    }

    fn take_end(&mut self, forward: bool) -> Option<RawEntry> {
        if forward {
            self.front.take()
        } else {
            self.back.take()
        }
    }
}

struct KWayMerge {
    sources: Vec<PeekableSource>,
    drop_tombstones: bool,
    errored: bool,
}

impl KWayMerge {
    fn step(&mut self, forward: bool) -> Option<Result<RawEntry, StoreError>> {
        if self.errored {
            return None;
        }
        loop {
            let mut best_idx: Option<usize> = None;
            for i in 0..self.sources.len() {
                if let Err(e) = self.sources[i].ensure_end(forward) {
                    self.errored = true;
                    return Some(Err(e));
                }
                if let Some(k) = self.sources[i].peek_key(forward) {
                    let better = match best_idx {
                        None => true,
                        Some(b) => {
                            let bk = self.sources[b].peek_key(forward).expect("peeked");
                            if forward {
                                k < bk
                            } else {
                                k > bk
                            }
                        }
                    };
                    if better {
                        best_idx = Some(i);
                    }
                }
            }
            let winner = best_idx?;
            let (win_k, win_v) = self.sources[winner].take_end(forward).expect("winner");
            for s in &mut self.sources[(winner + 1)..] {
                if s.peek_key(forward) == Some(win_k.as_slice()) {
                    let _ = s.take_end(forward);
                }
            }
            if self.drop_tombstones && win_v.is_none() {
                continue;
            }
            return Some(Ok((win_k, win_v)));
        }
    }
}

impl Iterator for KWayMerge {
    type Item = Result<RawEntry, StoreError>;
    fn next(&mut self) -> Option<Self::Item> {
        self.step(true)
    }
}

/// Lazy bidirectional K-way merge iterator over a [`WriteOnceSnapshot`].
///
/// Yields live deduplicated `(key, value)` pairs in ascending (`next`) or descending (`next_back`)
/// order, resolving newest-first across all runs and skipping tombstones.
pub struct WriteOnceRangeIter {
    inner: KWayMerge,
}

impl Iterator for WriteOnceRangeIter {
    type Item = Result<(Vec<u8>, Vec<u8>), StoreError>;
    fn next(&mut self) -> Option<Self::Item> {
        self.inner
            .step(true)
            .map(|r| r.map(|(k, v)| (k, v.expect("live"))))
    }
}

impl DoubleEndedIterator for WriteOnceRangeIter {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner
            .step(false)
            .map(|r| r.map(|(k, v)| (k, v.expect("live"))))
    }
}

// === What gets merged, and when ===

/// How many neighbours of a tier are merged.
const fn fanout(tier: u8) -> usize {
    if tier < WRITE_ONCE_TINY_TIER_LIMIT {
        WRITE_ONCE_TINY_FANOUT
    } else {
        WRITE_ONCE_FANOUT
    }
}

/// How many of the newest runs, given as (entries, bytes) from the newest on, a commit merges with
/// the `fresh` entries it brings. That is work a commit waits for, so it has a limit.
fn plan_commit(fresh: u64, newest_first: &[(u64, u64)]) -> usize {
    let (mut taken, mut entries, mut bytes) = (0, fresh, 0);
    loop {
        let (tier, mut end) = (size_tier(entries), taken);
        for &(run_entries, run_bytes) in &newest_first[taken..] {
            if size_tier(run_entries) > tier || bytes + run_bytes > COMMIT_MERGE_MAX_BYTES {
                break;
            }
            (end, entries, bytes) = (end + 1, entries + run_entries, bytes + run_bytes);
        }
        if 1 + end - taken < fanout(tier) {
            return taken;
        }
        taken = end;
    }
}

/// The runs to merge next, if any, for a store with runs of `entry_counts`, the newest first:
/// 1. neighbours of the same tier, once they are as many as its fanout (`2` for `tier < 4`, `4`
///    for `tier >= 4`),
/// 2. else, with more than [`WRITE_ONCE_USUAL_RUNS`], the neighbours of which the largest part
///    moves out of smaller runs. The two smallest neighbours are often the newest runs, and those
///    would be written again and again, however large they are.
fn plan_merge(entry_counts: &[u64]) -> Option<Range<usize>> {
    let mut start = 0;
    for same in entry_counts.chunk_by(|a, b| size_tier(*a) == size_tier(*b)) {
        let span = start..start + same.len();
        if same.len() >= fanout(size_tier(same[0])) {
            return Some(span);
        }
        start = span.end;
    }
    if entry_counts.len() <= WRITE_ONCE_USUAL_RUNS {
        return None;
    }
    let (mut best, mut best_moved) = (None, 0.0);
    for start in 0..entry_counts.len() {
        let (mut sum, mut largest) = (0.0, 0.0f64);
        for (i, &entries) in entry_counts.iter().enumerate().skip(start) {
            (sum, largest) = (sum + entries as f64, largest.max(entries as f64));
            let moved = (sum - largest) / sum;
            if moved > best_moved {
                (best, best_moved) = (Some(start..i + 1), moved);
            }
        }
    }
    best
}

// === Immutable pinned snapshot ===

/// Immutable pinned view of committed write-once runs.
///
/// Holding an `Arc<WriteOnceSnapshot>` keeps compacted old run files alive until dropped.
pub struct WriteOnceSnapshot {
    runs: Vec<Arc<RunReader>>,
}

impl WriteOnceSnapshot {
    /// Looks up `key` newest-first: `Some(Some(val))` on Put, `Some(None)` on Tombstone, `None`
    /// if absent from all runs.
    pub fn get(&self, key: &[u8]) -> Result<Option<Option<Vec<u8>>>, StoreError> {
        for run in &self.runs {
            if let Some(found) = run.get(key)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    /// Returns a lazy bidirectional [`WriteOnceRangeIter`] over `[start, end)` (empty `end` =
    /// unbounded), yielding live `(key, value)` pairs with tombstones skipped.
    pub fn range(&self, start: &[u8], end: &[u8]) -> Result<WriteOnceRangeIter, StoreError> {
        let sources = self
            .runs
            .iter()
            .map(|r| PeekableSource::from_run(Arc::clone(r), start, end))
            .collect();
        Ok(WriteOnceRangeIter {
            inner: KWayMerge {
                sources,
                drop_tombstones: true,
                errored: false,
            },
        })
    }

    /// Returns `(bloom_bytes, index_bytes)` held in RAM by this snapshot.
    #[must_use]
    pub fn ram_usage_bytes(&self) -> (usize, usize) {
        self.runs.iter().fold((0, 0), |(b, i), r| {
            let (rb, ri) = r.ram_usage_bytes();
            (b + rb, i + ri)
        })
    }

    #[must_use]
    pub fn run_count(&self) -> usize {
        self.runs.len()
    }

    #[must_use]
    pub fn entry_count_estimate(&self) -> u64 {
        self.runs.iter().map(|r| r.meta.entry_count).sum()
    }
}

// === Two-phase prepared commit & WriteOnceStore ===

struct StoreState {
    runs: Vec<Arc<RunReader>>,
    pending_prepare: bool,
    /// The merge under way, or the finished one that waits for the next commit.
    merge: Option<Merge>,
    /// No merge begins any more.
    stopping: bool,
    /// After a merge has failed: when the next one may begin, and how long that one waited.
    retry: Option<(Instant, Duration)>,
    /// Runs that a merge has replaced. To delete a file of gigabytes takes a while, so the thread
    /// that merges does it, once nobody reads them any more.
    replaced: Vec<Arc<RunReader>>,
    /// Merges stop after so many entries, and whether one has.
    #[cfg(any(test, feature = "test-hooks"))]
    held: Option<(usize, bool)>,
}

/// What a commit builds on.
struct Base {
    /// The runs of the store, with the result of a finished merge in the place of what it merged.
    runs: Vec<Arc<RunReader>>,
    /// That merge.
    installs: Option<Arc<MergeJob>>,
    /// How many of the newest runs no merge under way needs.
    free: usize,
}

/// What a commit brings: entries in order, each key once, and the heights that they come from.
struct Fresh {
    entries: Vec<RawEntry>,
    min_height: u64,
    max_height: u64,
}

impl Fresh {
    const NOTHING: Self = Self {
        entries: Vec::new(),
        min_height: u64::MAX,
        max_height: 0,
    };
}

impl StoreState {
    fn manifest(&self, next_run_id: u64) -> WriteOnceManifest {
        WriteOnceManifest {
            version: MANIFEST_VERSION,
            next_run_id,
            runs: self.runs.iter().map(|r| r.meta).collect(),
        }
    }

    fn begin_prepare(&mut self) -> Result<(), StoreError> {
        if self.pending_prepare {
            return Err(StoreError::InvalidArgument(
                "write_once commit already prepared".into(),
            ));
        }
        self.pending_prepare = true;
        Ok(())
    }

    fn base(&self) -> Base {
        let mut base = Base {
            runs: self.runs.clone(),
            installs: None,
            free: self.runs.len(),
        };
        if let Some(Merge { job, merged }) = &self.merge {
            let merging = job.span(self.runs.len());
            match merged {
                None => base.free = merging.start,
                Some(run) => {
                    base.runs.splice(merging, run.clone());
                    base.free = base.runs.len();
                    base.installs = Some(Arc::clone(job));
                }
            }
        }
        base
    }
}

/// Prepared, fsynced write-once commit awaiting atomic `RedbEngine` manifest commit.
///
/// **B2 crash-safety contract:** Dropping without calling [`WriteOnceStore::activate_committed`]
/// releases the store's `pending_prepare` guard WITHOUT unlinking prepared `.dat` files on disk,
/// so a commit-then-error fault never deletes a run referenced by the durable manifest. Any
/// genuine uncommitted orphan is safely reclaimed by [`WriteOnceStore::open`] on restart.
pub struct PreparedWriteOnceCommit {
    store_state: Arc<Mutex<StoreState>>,
    changed: Arc<Condvar>,
    manifest: WriteOnceManifest,
    manifest_bytes: Vec<u8>,
    next_runs: Vec<Arc<RunReader>>,
    created_count: usize,
    obsoleted_runs: Vec<Arc<RunReader>>,
    installs: Option<Arc<MergeJob>>,
    committed: bool,
}

impl PreparedWriteOnceCommit {
    #[inline]
    #[must_use]
    pub fn manifest_bytes(&self) -> &[u8] {
        &self.manifest_bytes
    }

    #[inline]
    #[must_use]
    pub fn manifest(&self) -> &WriteOnceManifest {
        &self.manifest
    }

    #[inline]
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.created_count == 0 && self.obsoleted_runs.is_empty() && self.installs.is_none()
    }
}

impl Drop for PreparedWriteOnceCommit {
    fn drop(&mut self) {
        if !self.committed {
            // B2: NEVER unlink prepared `.dat` files on drop/commit-error!
            self.store_state.lock().pending_prepare = false;
            self.changed.notify_all();
        }
    }
}

/// Crash-safe immutable sorted-run store for write-once `NomState` prefixes.
pub struct WriteOnceStore {
    dir: Option<PathBuf>,
    next_run_id: AtomicU64,
    state: Arc<Mutex<StoreState>>,
    /// Of `state`: a commit was published or dropped, or a merge has begun or ended.
    changed: Arc<Condvar>,
    snapshot: AtomicView<WriteOnceSnapshot>,
    #[cfg(test)]
    bloom_rescans: AtomicU64,
}

impl WriteOnceStore {
    /// Opens a `WriteOnceStore`. When `dir` is `Some(store_root)`, runs live under
    /// `<store_root>/write_once/`. Validates EVERY manifest run before removing unlisted orphan
    /// `run_*.dat` / `run_*.tmp` files.
    pub fn open(dir: Option<&Path>, manifest_bytes: Option<&[u8]>) -> Result<Self, StoreError> {
        let manifest = match manifest_bytes {
            Some(bytes) => WriteOnceManifest::decode(bytes)?,
            None => WriteOnceManifest::empty(),
        };
        let wo_dir = match dir {
            Some(root) => {
                let d = root.join(WRITE_ONCE_DIR_NAME);
                fs::create_dir_all(&d)?;
                Some(d)
            }
            None => {
                if !manifest.runs.is_empty() {
                    return Err(StoreError::InvalidArgument(
                        "in-memory WriteOnceStore cannot load non-empty manifest".into(),
                    ));
                }
                None
            }
        };

        let mut runs = Vec::new();
        if let Some(ref d) = wo_dir {
            runs = open_runs(d, &manifest)?;
            let live_ids: HashSet<u64> = manifest.runs.iter().map(|r| r.run_id).collect();
            let mut removed = false;
            for entry in fs::read_dir(d)? {
                let entry = entry?;
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|s| is_orphan_run_file(s, &live_ids))
                {
                    let _ = fs::remove_file(entry.path());
                    removed = true;
                }
            }
            if removed {
                sync_dir(d)?;
            }
        }

        let snap = Arc::new(WriteOnceSnapshot { runs: runs.clone() });
        let state = Arc::new(Mutex::new(StoreState {
            runs,
            pending_prepare: false,
            merge: None,
            stopping: false,
            retry: None,
            replaced: Vec::new(),
            #[cfg(any(test, feature = "test-hooks"))]
            held: None,
        }));
        Ok(Self {
            dir: wo_dir,
            next_run_id: AtomicU64::new(manifest.next_run_id.max(1)),
            state,
            changed: Arc::new(Condvar::new()),
            snapshot: AtomicView::new(snap),
            #[cfg(test)]
            bloom_rescans: AtomicU64::new(0),
        })
    }

    /// What a store in `dir` holds. Nothing is written, not even files without use are deleted.
    pub(crate) fn open_unchanged(
        dir: &Path,
        manifest_bytes: Option<&[u8]>,
    ) -> Result<Arc<WriteOnceSnapshot>, StoreError> {
        let runs = match manifest_bytes {
            Some(bytes) => open_runs(
                &dir.join(WRITE_ONCE_DIR_NAME),
                &WriteOnceManifest::decode(bytes)?,
            )?,
            None => Vec::new(),
        };
        Ok(Arc::new(WriteOnceSnapshot { runs }))
    }

    fn alloc_run_id(&self) -> Result<u64, StoreError> {
        let id = self.next_run_id.fetch_add(1, Ordering::AcqRel);
        if id == u64::MAX {
            return Err(StoreError::InvalidArgument(
                "write_once run_id overflow".into(),
            ));
        }
        Ok(id)
    }

    #[inline]
    #[must_use]
    pub fn snapshot(&self) -> Arc<WriteOnceSnapshot> {
        self.snapshot.load()
    }

    #[must_use]
    pub fn ram_usage_bytes(&self) -> (usize, usize) {
        self.snapshot.load().ram_usage_bytes()
    }

    #[must_use]
    pub fn run_count(&self) -> usize {
        self.snapshot.load().run_count()
    }

    #[must_use]
    pub fn manifest(&self) -> WriteOnceManifest {
        let st = self.state.lock();
        st.manifest(self.next_run_id.load(Ordering::Acquire))
    }

    /// Prepares a commit without publishing it to live readers or removing existing runs. It merges
    /// what it brings with small runs only, puts the result of a finished merge in its place, and
    /// waits for a merge if there would be more than [`WRITE_ONCE_MAX_RUNS`] runs otherwise.
    pub fn prepare_commit(
        &self,
        mut entries: Vec<RawEntry>,
        min_height: u64,
        max_height: u64,
    ) -> Result<PreparedWriteOnceCommit, StoreError> {
        // Stable sort preserves last-write-wins for duplicate keys within one batch.
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let mut deduped: Vec<RawEntry> = Vec::with_capacity(entries.len());
        for entry in entries {
            match deduped.last_mut() {
                Some(last) if last.0 == entry.0 => *last = entry,
                _ => deduped.push(entry),
            }
        }
        let fresh = Fresh {
            entries: deduped,
            min_height,
            max_height,
        };

        let mut prepared = self.begin_prepare()?;
        let (base, taken) = self.base_for(fresh.entries.len() as u64)?;
        self.prepare_runs(&mut prepared, base, taken, fresh)?;
        Ok(prepared)
    }

    /// Prepares a commit that merges all runs into one, which holds nothing that is deleted.
    pub(crate) fn prepare_merge(&self) -> Result<PreparedWriteOnceCommit, StoreError> {
        let mut prepared = self.begin_prepare()?;
        let base = self.base_without_merge();
        let all = base.runs.len();
        self.prepare_runs(&mut prepared, base, all, Fresh::NOTHING)?;
        Ok(prepared)
    }

    /// An empty commit. As long as it lives, no other one and no merge begins.
    fn begin_prepare(&self) -> Result<PreparedWriteOnceCommit, StoreError> {
        self.state.lock().begin_prepare()?;
        Ok(PreparedWriteOnceCommit {
            store_state: Arc::clone(&self.state),
            changed: Arc::clone(&self.changed),
            manifest: WriteOnceManifest::empty(),
            manifest_bytes: Vec::new(),
            next_runs: Vec::new(),
            created_count: 0,
            obsoleted_runs: Vec::new(),
            installs: None,
            committed: false,
        })
    }

    /// What a commit of so many entries builds on, and how many of the newest runs it merges with
    /// them.
    fn base_for(&self, fresh: u64) -> Result<(Base, usize), StoreError> {
        let mut st = self.state.lock();
        loop {
            let base = st.base();
            let newest = base.runs[..base.free].iter().map(|r| r.meta);
            let sizes: Vec<_> = newest.map(|m| (m.entry_count, m.file_len)).collect();
            let (new, taken) = match fresh {
                0 => (0, 0),
                _ => (1, plan_commit(fresh, &sizes)),
            };
            if base.runs.len() + new - taken <= WRITE_ONCE_MAX_RUNS
                || base.installs.is_some()
                || st.stopping
            {
                return Ok((base, taken));
            }
            if st.merge.is_some() {
                self.changed.wait(&mut st);
            } else {
                let Some(job) = self.begin_merge(&mut st)? else {
                    return Ok((base, taken));
                };
                drop(st);
                self.run_merge(&job)?;
                st = self.state.lock();
            }
        }
    }

    fn prepare_runs(
        &self,
        prepared: &mut PreparedWriteOnceCommit,
        base: Base,
        taken: usize,
        fresh: Fresh,
    ) -> Result<(), StoreError> {
        let (merged, kept) = base.runs.split_at(taken);
        let run = if fresh.entries.is_empty() && merged.is_empty() {
            None
        } else {
            self.write_run(self.alloc_run_id()?, fresh, merged, kept.is_empty(), |_| {
                true
            })?
        };
        prepared.created_count = usize::from(run.is_some());
        prepared.next_runs.extend(run.map(Arc::new));
        prepared.next_runs.extend_from_slice(kept);
        for run in &prepared.next_runs {
            // From now on a manifest on the disk may name it.
            run.storage.set_unlink_on_drop(false);
        }
        prepared.obsoleted_runs = merged.to_vec();
        prepared.installs = base.installs;
        prepared.manifest = WriteOnceManifest {
            version: MANIFEST_VERSION,
            next_run_id: self.next_run_id.load(Ordering::Acquire),
            runs: prepared.next_runs.iter().map(|r| r.meta).collect(),
        };
        prepared.manifest_bytes = prepared.manifest.encode();
        Ok(())
    }

    /// Writes `fresh` and `runs`, which are in order from the newest on, into one run. `None` if
    /// nothing is left of them, which only happens without the deletions. `go_on` gets asked before
    /// each entry, also one that is left out, and has its number.
    fn write_run(
        &self,
        run_id: u64,
        fresh: Fresh,
        runs: &[Arc<RunReader>],
        drop_tombstones: bool,
        go_on: impl Fn(usize) -> bool,
    ) -> Result<Option<RunReader>, StoreError> {
        let metas = || runs.iter().map(|r| r.meta);
        let entries = fresh.entries.len() as u64 + metas().map(|m| m.entry_count).sum::<u64>();
        let spec = RunBuildSpec {
            dir: self.dir.as_deref(),
            run_id,
            min_height: metas().fold(fresh.min_height, |min, m| min.min(m.min_height)),
            max_height: metas().fold(fresh.max_height, |max, m| max.max(m.max_height)),
            bloom_capacity: Some(entries),
            index: SparseIndex::for_merge(runs),
            #[cfg(test)]
            rescan_counter: Some(&self.bloom_rescans),
        };
        let fresh = Some(fresh.entries).filter(|entries| !entries.is_empty());
        let runs = runs.iter().map(Arc::clone);
        let sources = fresh.into_iter().map(PeekableSource::from_mem);
        let sources = sources.chain(runs.map(|r| PeekableSource::from_run(r, &[], &[])));
        let merge = KWayMerge {
            sources: sources.collect(),
            drop_tombstones: false,
            errored: false,
        };
        let entries = merge.enumerate().map(|(i, entry)| match go_on(i) {
            true => entry,
            false => Err(StoreError::Closed),
        });
        let kept = entries.filter(|entry| !(drop_tombstones && matches!(entry, Ok((_, None)))));
        build_run_streaming(spec, kept)
    }

    /// Publishes a prepared commit AFTER `RedbEngine::commit_batch` succeeds and marks compacted
    /// old runs for deferred unlink once all pinned snapshots drop.
    pub fn activate_committed(
        &self,
        mut prepared: PreparedWriteOnceCommit,
    ) -> Arc<WriteOnceSnapshot> {
        debug_assert!(Arc::ptr_eq(&prepared.store_state, &self.state));
        prepared.committed = true;
        let new_snap = Arc::new(WriteOnceSnapshot {
            runs: prepared.next_runs.clone(),
        });
        let installed = prepared.installs.take();
        let replaced = installed.iter().flat_map(|job| &job.runs);
        for old in prepared.obsoleted_runs.iter().chain(replaced.clone()) {
            old.storage.set_unlink_on_drop(true);
        }
        {
            let mut st = self.state.lock();
            st.runs = std::mem::take(&mut prepared.next_runs);
            st.pending_prepare = false;
            if installed.is_some() {
                st.merge = None;
            }
            st.replaced.extend(replaced.cloned());
        }
        self.snapshot.store(Arc::clone(&new_snap));
        self.changed.notify_all();
        new_snap
    }

    /// Releases the pending-prepare guard after a failed `RedbEngine::commit_batch` WITHOUT
    /// unlinking prepared `.dat` files on disk (B2: crash-safe under commit-then-error faults).
    pub(crate) fn discard_uncommitted_after_commit_error(&self, prepared: PreparedWriteOnceCommit) {
        drop(prepared);
    }

    /// Streaming constant-key-RAM bulk preloader for pre-sorted unique `(key, val)` pairs.
    /// Activates the built run immediately and returns the updated encoded manifest bytes.
    pub fn bulk_preload_sorted_run(
        &self,
        level: u8,
        min_height: u64,
        max_height: u64,
        sorted_iter: impl Iterator<Item = (Vec<u8>, Vec<u8>)>,
    ) -> Result<Vec<u8>, StoreError> {
        if level > WRITE_ONCE_MAX_LEVEL {
            return Err(StoreError::InvalidArgument(format!(
                "write_once level {level} > {WRITE_ONCE_MAX_LEVEL}"
            )));
        }
        let bloom_capacity = match sorted_iter.size_hint() {
            (lo, Some(hi)) if lo == hi && lo > 0 => Some(lo as u64),
            _ => None,
        };
        {
            let mut st = self.state.lock();
            if st.runs.len() >= WRITE_ONCE_MAX_RUNS {
                return Err(StoreError::InvalidArgument(
                    "write_once store already at WRITE_ONCE_MAX_RUNS".into(),
                ));
            }
            st.begin_prepare()?;
        }
        let run_id = match self.alloc_run_id() {
            Ok(id) => id,
            Err(e) => {
                self.state.lock().pending_prepare = false;
                return Err(e);
            }
        };

        let built = build_run_streaming(
            RunBuildSpec {
                dir: self.dir.as_deref(),
                run_id,
                min_height,
                max_height,
                bloom_capacity,
                index: SparseIndex::default(),
                #[cfg(test)]
                rescan_counter: Some(&self.bloom_rescans),
            },
            sorted_iter.map(|(k, v)| Ok((k, Some(v)))),
        );
        let opt_reader = match built {
            Ok(r) => r,
            Err(e) => {
                self.state.lock().pending_prepare = false;
                return Err(e);
            }
        };

        let mut st = self.state.lock();
        if let Some(reader) = opt_reader {
            st.runs.insert(0, Arc::new(reader));
        }
        st.pending_prepare = false;
        let manifest_bytes = st
            .manifest(self.next_run_id.load(Ordering::Acquire))
            .encode();
        let new_snap = Arc::new(WriteOnceSnapshot {
            runs: st.runs.clone(),
        });
        drop(st);
        self.snapshot.store(new_snap);
        Ok(manifest_bytes)
    }
}

fn open_runs(dir: &Path, manifest: &WriteOnceManifest) -> Result<Vec<Arc<RunReader>>, StoreError> {
    let runs = manifest.runs.iter().map(|meta| {
        let path = dir.join(run_file_name(meta.run_id));
        Ok(Arc::new(RunReader::open_file(path, *meta)?))
    });
    runs.collect()
}

fn is_orphan_run_file(name: &str, live_ids: &HashSet<u64>) -> bool {
    let Some(rest) = name.strip_prefix("run_") else {
        return false;
    };
    if let Some(num) = rest.strip_suffix(".tmp") {
        return !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit());
    }
    rest.strip_suffix(".dat")
        .and_then(|num| num.parse::<u64>().ok())
        .is_some_and(|id| !live_ids.contains(&id))
}

#[cfg(test)]
mod merge_test;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use zenon_common::fs_lock::ScratchDir;
    use zenon_testkit::{check_prop, prop_assert, prop_assert_eq};

    use super::*;
    use crate::height_log::crc32c;

    fn mk_addr_key(outer: u8, addr_byte: u8, inner: u8, suffix: &[u8]) -> Vec<u8> {
        let mut k = Vec::with_capacity(22 + suffix.len());
        k.push(outer);
        k.extend_from_slice(&[addr_byte; 20]);
        k.push(inner);
        k.extend_from_slice(suffix);
        k
    }

    pub(super) fn mk_wo_hash_key(prefix: u8, id: u64) -> Vec<u8> {
        let mut k = vec![prefix; 33];
        k[1..9].copy_from_slice(&id.to_be_bytes());
        k
    }

    #[test]
    fn prefix_classification_and_range_overlap_exactness() {
        assert!(is_write_once_key(&mk_wo_hash_key(0x01, 1)));
        assert!(is_write_once_key(&mk_wo_hash_key(0x05, 1)));
        assert!(is_write_once_key(&mk_wo_hash_key(0x09, 1)));
        assert!(is_write_once_key(&mk_addr_key(0x03, 0xAA, 0x01, &[1; 32])));
        assert!(is_write_once_key(&mk_addr_key(0x03, 0xAA, 0x02, &[0; 8])));
        assert!(is_write_once_key(&mk_addr_key(0x03, 0xAA, 0x06, &[2; 32])));
        assert!(is_write_once_key(&mk_addr_key(0x04, 0xBB, 0x04, &[3; 32])));
        assert!(is_write_once_key(&mk_addr_key(0x04, 0xBB, 0x06, &[4; 32])));

        assert!(!is_write_once_key(&[]));
        assert!(!is_write_once_key(&[0x00]));
        assert!(!is_write_once_key(&[0x02, 0, 0, 0, 0, 0, 0, 0, 1]));
        assert!(!is_write_once_key(&[0x03; 21]));
        assert!(!is_write_once_key(&[0x04; 21]));
        assert!(!is_write_once_key(&mk_addr_key(0x03, 0xAA, 0x00, &[])));
        assert!(!is_write_once_key(&mk_addr_key(0x03, 0xAA, 0x03, &[0; 10])));
        assert!(!is_write_once_key(&mk_addr_key(0x03, 0xAA, 0x04, &[0; 32])));
        assert!(!is_write_once_key(&mk_addr_key(0x03, 0xAA, 0x05, &[])));
        assert!(!is_write_once_key(&mk_addr_key(0x03, 0xAA, 0x07, &[])));
        assert!(!is_write_once_key(&mk_addr_key(0x04, 0xBB, 0x05, &[0; 32])));
        assert!(!is_write_once_key(&mk_addr_key(0x04, 0xBB, 0x07, &[])));
        assert!(!is_write_once_key(&mk_addr_key(0x04, 0xBB, 0x08, &[0; 8])));
        assert!(!is_write_once_key(&[0x08; 21]));
        assert!(!is_write_once_key(&[0x0A; 33]));

        assert!(!range_may_overlap_write_once(&[0x00], &[0x01]));
        assert!(!range_may_overlap_write_once(&[0x02], &[0x03]));
        assert!(!range_may_overlap_write_once(&[0x06], &[0x09]));
        assert!(!range_may_overlap_write_once(&[0x08], &[0x09]));
        assert!(!range_may_overlap_write_once(&[0x0A], &[]));
        assert!(!range_may_overlap_write_once(&[0x05], &[0x01]));
        assert!(!range_may_overlap_write_once(
            &mk_addr_key(0x03, 0xAA, 0x04, &[]),
            &mk_addr_key(0x03, 0xAA, 0x05, &[]),
        ));
        assert!(!range_may_overlap_write_once(
            &mk_addr_key(0x04, 0xBB, 0x05, &[]),
            &mk_addr_key(0x04, 0xBB, 0x06, &[]),
        ));
        assert!(!range_may_overlap_write_once(
            &mk_addr_key(0x04, 0xBB, 0x07, &[]),
            &mk_addr_key(0x04, 0xBB, 0x09, &[]),
        ));

        assert!(range_may_overlap_write_once(&[], &[]));
        assert!(range_may_overlap_write_once(&[0x01], &[0x02]));
        assert!(range_may_overlap_write_once(&[0x03], &[0x04]));
        assert!(range_may_overlap_write_once(&[0x04], &[0x05]));
        assert!(range_may_overlap_write_once(&[0x05], &[0x06]));
        assert!(range_may_overlap_write_once(&[0x09], &[]));
        assert!(range_may_overlap_write_once(
            &mk_addr_key(0x03, 0xAA, 0x01, &[]),
            &mk_addr_key(0x03, 0xAA, 0x02, &[]),
        ));
        assert!(range_may_overlap_write_once(
            &mk_addr_key(0x03, 0xAA, 0x05, &[1]),
            &mk_addr_key(0x03, 0xAA, 0x06, &[0]),
        ));
        assert!(range_may_overlap_write_once(
            &mk_addr_key(0x04, 0xBB, 0x04, &[]),
            &mk_addr_key(0x04, 0xBB, 0x05, &[]),
        ));
    }

    #[test]
    fn prop_range_overlap_never_has_false_negatives() {
        check_prop("prop_range_overlap_never_has_false_negatives", |g| {
            let gen_key = |g: &mut zenon_testkit::Gen| -> Vec<u8> {
                match g.range_u64(0..=5) {
                    0 => vec![g.range_u64(0..=12) as u8],
                    1 => mk_wo_hash_key(g.range_u64(0..=12) as u8, g.u64()),
                    2 => {
                        let outer = if g.bool() { 0x03 } else { 0x04 };
                        let addr = g.range_u64(0..=3) as u8;
                        let inner = g.range_u64(0..=9) as u8;
                        let tail = g.bytes(0..=4);
                        mk_addr_key(outer, addr, inner, &tail)
                    }
                    _ => g.bytes(0..=26),
                }
            };
            let start = gen_key(g);
            let end = if g.bool() { Vec::new() } else { gen_key(g) };
            let k = gen_key(g);
            let in_range = k.as_slice() >= start.as_slice()
                && (end.is_empty() || k.as_slice() < end.as_slice());
            if in_range && is_write_once_key(&k) {
                prop_assert!(range_may_overlap_write_once(&start, &end));
            }
            Ok(())
        });
    }

    #[test]
    fn crc32c_streaming_matches_height_log_crc32c() {
        check_prop("crc32c_streaming_matches_height_log_crc32c", |g| {
            let data = g.bytes(0..=512);
            let split = if data.is_empty() {
                0
            } else {
                g.range_usize(0..=data.len())
            };
            let mut h = Crc32cHasher::new();
            h.update(&data[..split]);
            h.update(&data[split..]);
            prop_assert_eq!(h.finalize(), crc32c(&data));
            Ok(())
        });
    }

    #[test]
    fn manifest_encode_decode_and_corruption_rejection() {
        let m = WriteOnceManifest {
            version: MANIFEST_VERSION,
            next_run_id: 12,
            runs: vec![
                RunMeta {
                    run_id: 9,
                    level: size_tier(50),
                    min_height: 11,
                    max_height: 20,
                    entry_count: 50,
                    file_len: 1024,
                },
                // Interior compacted run can have a higher run_id than a newer run at idx 0.
                RunMeta {
                    run_id: 11,
                    level: size_tier(500),
                    min_height: 1,
                    max_height: 10,
                    entry_count: 500,
                    file_len: 8192,
                },
            ],
        };
        let enc = m.encode();
        assert_eq!(WriteOnceManifest::decode(&enc).unwrap(), m);
        assert!(matches!(
            WriteOnceManifest::decode(&enc[..enc.len() - 1]),
            Err(StoreError::Corrupt(_))
        ));
        let mut trailing = enc.clone();
        trailing.push(0);
        assert!(matches!(
            WriteOnceManifest::decode(&trailing),
            Err(StoreError::Corrupt(_))
        ));
        let mut flipped = enc.clone();
        flipped[15] ^= 0x01;
        assert!(matches!(
            WriteOnceManifest::decode(&flipped),
            Err(StoreError::Corrupt(_))
        ));
        // Duplicate run_id MUST be rejected.
        let dup_id = WriteOnceManifest {
            version: MANIFEST_VERSION,
            next_run_id: 12,
            runs: vec![m.runs[0], m.runs[0]],
        }
        .encode();
        assert!(matches!(
            WriteOnceManifest::decode(&dup_id),
            Err(StoreError::Corrupt(_))
        ));
        // Mismatched size_tier level MUST be rejected.
        let mut bad_tier = m.clone();
        bad_tier.runs[0].level += 1;
        assert!(matches!(
            WriteOnceManifest::decode(&bad_tier.encode()),
            Err(StoreError::Corrupt(_))
        ));
    }

    #[test]
    fn put_tombstone_reput_shadowing_and_reopen_file_and_mem() {
        for persistent in [false, true] {
            let dir = ScratchDir::new("zenon_wo_shadow").unwrap();
            let root = persistent.then_some(dir.path());
            let store = WriteOnceStore::open(root, None).unwrap();

            let k1 = mk_wo_hash_key(0x01, 1);
            let k2 = mk_wo_hash_key(0x05, 2);
            let k3 = mk_addr_key(0x03, 0x11, 0x02, &1u64.to_be_bytes());

            let p1 = store
                .prepare_commit(
                    vec![
                        (k1.clone(), Some(b"v1-old".to_vec())),
                        (k1.clone(), Some(b"v1".to_vec())),
                        (k2.clone(), Some(b"v2".to_vec())),
                        (k3.clone(), Some(b"v3".to_vec())),
                    ],
                    1,
                    1,
                )
                .unwrap();
            let s1 = store.activate_committed(p1);
            assert_eq!(s1.get(&k1).unwrap(), Some(Some(b"v1".to_vec())));
            assert_eq!(s1.get(&k2).unwrap(), Some(Some(b"v2".to_vec())));

            let p2 = store
                .prepare_commit(
                    vec![(k1.clone(), None), (k2.clone(), Some(b"v2-new".to_vec()))],
                    2,
                    2,
                )
                .unwrap();
            let s2 = store.activate_committed(p2);
            assert!(matches!(s2.get(&k1).unwrap(), None | Some(None)));
            assert_eq!(s2.get(&k2).unwrap(), Some(Some(b"v2-new".to_vec())));
            assert_eq!(s1.get(&k1).unwrap(), Some(Some(b"v1".to_vec())));

            let p3 = store
                .prepare_commit(
                    vec![
                        (k1.clone(), Some(b"v1-reborn".to_vec())),
                        (k3.clone(), None),
                    ],
                    3,
                    3,
                )
                .unwrap();
            let m_bytes = p3.manifest_bytes().to_vec();
            let s3 = store.activate_committed(p3);
            assert_eq!(s3.get(&k1).unwrap(), Some(Some(b"v1-reborn".to_vec())));
            assert!(matches!(s3.get(&k3).unwrap(), None | Some(None)));
            assert_eq!(s3.get(&mk_wo_hash_key(0x09, 99)).unwrap(), None);

            let fwd: Vec<_> = s3
                .range(&[], &[])
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            let rev: Vec<_> = s3
                .range(&[], &[])
                .unwrap()
                .rev()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            let mut expected = vec![
                (k1.clone(), b"v1-reborn".to_vec()),
                (k2.clone(), b"v2-new".to_vec()),
            ];
            expected.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(fwd, expected);
            let mut expected_rev = expected.clone();
            expected_rev.reverse();
            assert_eq!(rev, expected_rev);

            if persistent {
                drop((s1, s2, s3, store));
                let reopened = WriteOnceStore::open(root, Some(&m_bytes)).unwrap();
                let snap = reopened.snapshot();
                assert_eq!(snap.get(&k1).unwrap(), Some(Some(b"v1-reborn".to_vec())));
                assert_eq!(snap.get(&k2).unwrap(), Some(Some(b"v2-new".to_vec())));
                assert!(matches!(snap.get(&k3).unwrap(), None | Some(None)));
                assert_eq!(
                    snap.range(&[], &[])
                        .unwrap()
                        .collect::<Result<Vec<_>, _>>()
                        .unwrap(),
                    expected
                );
            }
        }
    }

    #[test]
    fn multi_level_compaction_preserves_tombstones_over_older_runs_and_drops_at_bottom() {
        let dir = ScratchDir::new("zenon_wo_compact").unwrap();
        let store = WriteOnceStore::open(Some(dir.path()), None).unwrap();
        let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();

        // Preload an older tier-3 run (`1,000` keys) so subsequent small/medium compactions stay
        // ABOVE it and MUST preserve tombstones shadowing `victim`!
        let victim = mk_wo_hash_key(0x01, 500);
        let base_iter = (0u64..1000).map(|i| {
            let k = mk_wo_hash_key(0x01, i);
            let v = format!("base-{i}").into_bytes();
            (k, v)
        });
        for i in 0u64..1000 {
            model.insert(mk_wo_hash_key(0x01, i), format!("base-{i}").into_bytes());
        }
        let _ = store
            .bulk_preload_sorted_run(WRITE_ONCE_MAX_LEVEL, 1, 1, base_iter)
            .unwrap();

        let rescans_before = store.bloom_rescans.load(Ordering::Relaxed);
        for h in 2u64..=120 {
            let mut ops = Vec::new();
            let k = mk_wo_hash_key(0x01, 10_000 + h);
            let v = format!("val-{h}").into_bytes();
            ops.push((k.clone(), Some(v.clone())));
            model.insert(k, v);
            if h == 10 {
                ops.push((victim.clone(), None));
                model.remove(&victim);
            } else if h.is_multiple_of(7) && h > 10 {
                let del_k = mk_wo_hash_key(0x01, h);
                ops.push((del_k.clone(), None));
                model.remove(&del_k);
            }
            let prep = store.prepare_commit(ops, h, h).unwrap();
            assert!(prep.manifest().runs.len() <= WRITE_ONCE_MAX_RUNS);
            store.activate_committed(prep);
        }
        // N30: Single-pass Bloom during all merges -> ZERO block rescans!
        assert_eq!(store.bloom_rescans.load(Ordering::Relaxed), rescans_before);

        let snap = store.snapshot();
        // `victim` was deleted above the preloaded base run and MUST stay tombstoned!
        assert_eq!(snap.get(&victim).unwrap(), Some(None));
        assert_eq!(
            snap.range(&[], &[])
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap(),
            model.into_iter().collect::<Vec<_>>()
        );

        // Bottommost compaction with all keys deleted MUST drop tombstones and collapse to 0 runs.
        let dir2 = ScratchDir::new("zenon_wo_drop_tomb").unwrap();
        let store2 = WriteOnceStore::open(Some(dir2.path()), None).unwrap();
        let k = mk_wo_hash_key(0x05, 42);
        let p1 = store2
            .prepare_commit(vec![(k.clone(), Some(b"x".to_vec()))], 1, 1)
            .unwrap();
        store2.activate_committed(p1);
        let p2 = store2
            .prepare_commit(vec![(k.clone(), None)], 2, 2)
            .unwrap();
        store2.activate_committed(p2);
        assert_eq!(store2.run_count(), 0);
        assert_eq!(store2.snapshot().get(&k).unwrap(), None);
    }

    #[test]
    fn b1_live_tip_stress_enforces_max_runs_cap_and_log_write_amp() {
        // Part 1 (Memory): 10,000 consecutive single-key commits, without any merge beside them —
        // assert `run_count <= 12` at EVERY step, all 10,000 keys readable, and O(N log N) total
        // entries written (not O(N^2))!
        let mem_store = WriteOnceStore::open(None, None).unwrap();
        let mut total_entries_written = 0u64;
        for h in 1u64..=10_000 {
            let p = mem_store
                .prepare_commit(
                    vec![(mk_wo_hash_key(0x01, h), h.to_be_bytes().to_vec())]
                        .into_iter()
                        .map(|(k, v)| (k, Some(v)))
                        .collect(),
                    h,
                    h,
                )
                .unwrap();
            let prev_ids: HashSet<u64> =
                mem_store.manifest().runs.iter().map(|r| r.run_id).collect();
            for r in &p.manifest().runs {
                if !prev_ids.contains(&r.run_id) {
                    total_entries_written += r.entry_count;
                }
            }
            assert!(
                p.manifest().runs.len() <= WRITE_ONCE_USUAL_RUNS,
                "step {h}: run_count {} > {WRITE_ONCE_USUAL_RUNS}",
                p.manifest().runs.len()
            );
            mem_store.activate_committed(p);
        }
        // Amortized write amp for 10,000 single-key commits MUST stay O(N log N) (< 30x, vs 5000x O(N^2)).
        assert!(
            total_entries_written < 30 * 10_000,
            "write amp too high: {total_entries_written} entries for 10,000 commits"
        );
        let msnap = mem_store.snapshot();
        for h in [1u64, 2, 511, 512, 513, 4096, 9999, 10_000] {
            assert_eq!(
                msnap.get(&mk_wo_hash_key(0x01, h)).unwrap(),
                Some(Some(h.to_be_bytes().to_vec()))
            );
        }

        // Part 2 (Disk): 600 consecutive single-key commits (well past old 512-flush L3 cap) ->
        // assert `run_count <= 12` at EVERY step, on-disk `.dat` count <= 12, 0 Bloom rescans,
        // and full reopen verification!
        let dir = ScratchDir::new("zenon_wo_b1_disk").unwrap();
        let wo_dir = dir.path().join(WRITE_ONCE_DIR_NAME);
        let disk_store = WriteOnceStore::open(Some(dir.path()), None).unwrap();
        let rescans_before = disk_store.bloom_rescans.load(Ordering::Relaxed);
        let mut last_manifest = Vec::new();
        for h in 1u64..=600 {
            let p = disk_store
                .prepare_commit(
                    vec![(mk_wo_hash_key(0x01, h), Some(h.to_be_bytes().to_vec()))],
                    h,
                    h,
                )
                .unwrap();
            assert!(p.manifest().runs.len() <= WRITE_ONCE_USUAL_RUNS);
            last_manifest = p.manifest_bytes().to_vec();
            disk_store.activate_committed(p);
        }
        assert_eq!(
            disk_store.bloom_rescans.load(Ordering::Relaxed),
            rescans_before
        );
        let dat_files = fs::read_dir(&wo_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_str().is_some_and(|s| s.ends_with(".dat")))
            .count();
        assert!(
            dat_files <= WRITE_ONCE_USUAL_RUNS,
            "disk .dat count {dat_files} > {WRITE_ONCE_USUAL_RUNS}"
        );
        drop(disk_store);

        let reopened = WriteOnceStore::open(Some(dir.path()), Some(&last_manifest)).unwrap();
        let snap = reopened.snapshot();
        assert!(snap.run_count() <= WRITE_ONCE_USUAL_RUNS);
        for h in 1u64..=600 {
            assert_eq!(
                snap.get(&mk_wo_hash_key(0x01, h)).unwrap(),
                Some(Some(h.to_be_bytes().to_vec()))
            );
        }

        // Part 3: the planner alone, with 25 large runs of ten tiers, goes on until 12 are left.
        let mut runs: Vec<u64> = (0..25).map(|i| 1u64 << (12 + (i % 10))).collect();
        while let Some(span) = plan_merge(&runs) {
            let merged = runs[span.clone()].iter().sum();
            runs.splice(span, [merged]);
        }
        assert!(
            runs.len() <= WRITE_ONCE_USUAL_RUNS,
            "planner left {} runs",
            runs.len()
        );
    }

    #[test]
    fn n32_prepare_commit_binds_max_runs_cap_end_to_end() {
        // N32: Preload 32 runs with alternating size tiers (`tier 0` = 1 key, `tier 1` = 8 keys)
        // so NO two adjacent runs share a tier. No thread merges here, and a 33rd run through
        // `prepare_commit` + `activate_committed` cannot trigger any same-tier fanout merge; ONLY
        // the `WRITE_ONCE_MAX_RUNS` hard-cap branch binds `run_count() <= 32`!
        let dir = ScratchDir::new("zenon_wo_n32_cap").unwrap();
        let store = WriteOnceStore::open(Some(dir.path()), None).unwrap();
        let mut expected = BTreeMap::new();
        let mut next_key = 0u64;

        // Preload oldest-to-newest (bulk_preload inserts at index 0), alternating 1 and 8 keys so
        // the resulting `runs` order is `[t1(8), t0(1), t1(8), t0(1), ..., t0(1)]` (32 runs).
        for idx in 0..WRITE_ONCE_MAX_RUNS {
            let count: u64 = if idx % 2 == 0 { 1 } else { 8 };
            let mut batch = Vec::with_capacity(count as usize);
            for _ in 0..count {
                let k = mk_wo_hash_key(0x01, next_key);
                let v = next_key.to_be_bytes().to_vec();
                expected.insert(k.clone(), v.clone());
                batch.push((k, v));
                next_key += 1;
            }
            let _ = store
                .bulk_preload_sorted_run(
                    size_tier(count),
                    idx as u64 + 1,
                    idx as u64 + 1,
                    batch.into_iter(),
                )
                .unwrap();
        }
        assert_eq!(store.run_count(), WRITE_ONCE_MAX_RUNS);

        // Commit 2 additional tier-0 runs end-to-end through `prepare_commit` + `activate_committed`.
        // The first makes 33 runs `[t0(1), t1(8), t0(1), ...]` with zero same-tier spans, so the
        // hard cap merges the old ones: all of them, since nearly all of that moves out of smaller
        // runs.
        let mut last_manifest = Vec::new();
        for step in 1u64..=2 {
            let k = mk_wo_hash_key(0x01, next_key);
            let v = next_key.to_be_bytes().to_vec();
            expected.insert(k.clone(), v.clone());
            next_key += 1;
            let h = WRITE_ONCE_MAX_RUNS as u64 + step;
            let prep = store.prepare_commit(vec![(k, Some(v))], h, h).unwrap();
            assert!(
                prep.manifest().runs.len() <= WRITE_ONCE_MAX_RUNS,
                "N32: prepare_commit exceeded WRITE_ONCE_MAX_RUNS ({} > {})",
                prep.manifest().runs.len(),
                WRITE_ONCE_MAX_RUNS
            );
            last_manifest = prep.manifest_bytes().to_vec();
            store.activate_committed(prep);
            assert!(store.run_count() <= WRITE_ONCE_MAX_RUNS);
        }
        drop(store);

        // Reopen from persisted manifest and verify all 146 keys survive intact with <= 32 runs!
        let reopened = WriteOnceStore::open(Some(dir.path()), Some(&last_manifest)).unwrap();
        assert!(reopened.run_count() <= WRITE_ONCE_MAX_RUNS);
        let snap = reopened.snapshot();
        for (k, v) in &expected {
            assert_eq!(snap.get(k).unwrap(), Some(Some(v.clone())));
        }
        let scanned: BTreeMap<Vec<u8>, Vec<u8>> = snap
            .range(&[], &[])
            .unwrap()
            .collect::<Result<BTreeMap<_, _>, _>>()
            .unwrap();
        assert_eq!(scanned, expected);
    }

    #[test]
    fn pinned_snapshot_stays_readable_across_compaction_and_unlinks_on_drop() {
        let dir = ScratchDir::new("zenon_wo_pin").unwrap();
        let wo_dir = dir.path().join(WRITE_ONCE_DIR_NAME);
        let store = WriteOnceStore::open(Some(dir.path()), None).unwrap();

        let p1 = store
            .prepare_commit(vec![(mk_wo_hash_key(0x01, 1), Some(vec![1u8; 16]))], 1, 1)
            .unwrap();
        store.activate_committed(p1);
        assert_eq!(store.run_count(), 1);
        let old_id = store.manifest().runs[0].run_id;
        let pinned = store.snapshot();

        // 2nd tier-0 commit compacts [new, old] into one tier-0 run, obsoleting `old_id`!
        let p2 = store
            .prepare_commit(vec![(mk_wo_hash_key(0x01, 2), Some(vec![2u8; 16]))], 2, 2)
            .unwrap();
        let new_snap = store.activate_committed(p2);
        assert_eq!(new_snap.run_count(), 1);
        assert_ne!(store.manifest().runs[0].run_id, old_id);

        // Old run MUST stay on disk & readable through `pinned` until `pinned` drops!
        assert!(wo_dir.join(run_file_name(old_id)).exists());
        assert_eq!(
            pinned.get(&mk_wo_hash_key(0x01, 1)).unwrap(),
            Some(Some(vec![1u8; 16]))
        );
        assert_eq!(pinned.get(&mk_wo_hash_key(0x01, 2)).unwrap(), None);

        drop(pinned);
        assert!(
            !wo_dir.join(run_file_name(old_id)).exists(),
            "obsoleted run {old_id} was not unlinked on drop"
        );
        assert_eq!(
            new_snap
                .range(&[], &[])
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn b2_discard_and_drop_never_unlink_prepared_run_and_open_cleans_orphans() {
        // Case A: Commit-then-error recovery — discard & Drop MUST NOT unlink prepared `.dat`
        // files, monotonic `next_run_id` prevents clobbering, and reopening with `m2` recovers
        // cleanly while deleting unlisted `id3`!
        let dir_a = ScratchDir::new("zenon_wo_b2_commit_then_err").unwrap();
        let wo_dir_a = dir_a.path().join(WRITE_ONCE_DIR_NAME);
        let store_a = WriteOnceStore::open(Some(dir_a.path()), None).unwrap();

        let p1 = store_a
            .prepare_commit(vec![(mk_wo_hash_key(0x01, 1), Some(b"ok".to_vec()))], 1, 1)
            .unwrap();
        store_a.activate_committed(p1);

        let p2 = store_a
            .prepare_commit(
                vec![(mk_wo_hash_key(0x01, 2), Some(b"commit-then-err".to_vec()))],
                2,
                2,
            )
            .unwrap();
        let id2 = p2.manifest().runs[0].run_id;
        let m2 = p2.manifest_bytes().to_vec();
        assert!(wo_dir_a.join(run_file_name(id2)).exists());
        store_a.discard_uncommitted_after_commit_error(p2);
        assert!(
            wo_dir_a.join(run_file_name(id2)).exists(),
            "B2 violation: discard unlinked prepared run {id2}"
        );
        assert_eq!(
            store_a.snapshot().get(&mk_wo_hash_key(0x01, 2)).unwrap(),
            None
        );

        let p3 = store_a
            .prepare_commit(
                vec![(mk_wo_hash_key(0x01, 3), Some(b"dropped".to_vec()))],
                3,
                3,
            )
            .unwrap();
        let id3 = p3.manifest().runs[0].run_id;
        assert!(id3 > id2, "next_run_id must stay strictly monotonic");
        assert!(wo_dir_a.join(run_file_name(id3)).exists());
        drop(p3);
        assert!(
            wo_dir_a.join(run_file_name(id3)).exists(),
            "B2 violation: Drop unlinked prepared run {id3}"
        );
        assert!(wo_dir_a.join(run_file_name(id2)).exists());
        drop(store_a);

        let recovered_m2 = WriteOnceStore::open(Some(dir_a.path()), Some(&m2)).unwrap();
        assert_eq!(
            recovered_m2
                .snapshot()
                .get(&mk_wo_hash_key(0x01, 2))
                .unwrap(),
            Some(Some(b"commit-then-err".to_vec()))
        );
        assert!(!wo_dir_a.join(run_file_name(id3)).exists());
        drop(recovered_m2);

        // Case B: Genuine pre-commit failure — reopening with durable `m1` cleans up uncommitted
        // `id_uncommitted` and orphan `.tmp` while keeping `m1`'s live run and unrelated files!
        let dir_b = ScratchDir::new("zenon_wo_b2_pre_commit_err").unwrap();
        let wo_dir_b = dir_b.path().join(WRITE_ONCE_DIR_NAME);
        let store_b = WriteOnceStore::open(Some(dir_b.path()), None).unwrap();
        let pb1 = store_b
            .prepare_commit(vec![(mk_wo_hash_key(0x01, 1), Some(b"ok".to_vec()))], 1, 1)
            .unwrap();
        let m1 = pb1.manifest_bytes().to_vec();
        store_b.activate_committed(pb1);
        let pb2 = store_b
            .prepare_commit(
                vec![(mk_wo_hash_key(0x01, 2), Some(b"pre-err".to_vec()))],
                2,
                2,
            )
            .unwrap();
        let id_uncommitted = pb2.manifest().runs[0].run_id;
        store_b.discard_uncommitted_after_commit_error(pb2);
        assert!(wo_dir_b.join(run_file_name(id_uncommitted)).exists());
        drop(store_b);

        let orphan_tmp = wo_dir_b.join("run_000100.tmp");
        let unrelated = wo_dir_b.join("keep.txt");
        fs::write(&orphan_tmp, b"partial").unwrap();
        fs::write(&unrelated, b"untouched").unwrap();
        let reopened_m1 = WriteOnceStore::open(Some(dir_b.path()), Some(&m1)).unwrap();
        assert!(!wo_dir_b.join(run_file_name(id_uncommitted)).exists());
        assert!(!orphan_tmp.exists());
        assert!(unrelated.exists());
        assert_eq!(
            reopened_m1
                .snapshot()
                .get(&mk_wo_hash_key(0x01, 1))
                .unwrap(),
            Some(Some(b"ok".to_vec()))
        );
    }

    #[test]
    fn bit_rot_detection_in_header_index_bloom_footer_and_data_block() {
        let dir = ScratchDir::new("zenon_wo_rot").unwrap();
        let wo_dir = dir.path().join(WRITE_ONCE_DIR_NAME);
        let store = WriteOnceStore::open(Some(dir.path()), None).unwrap();
        let k = mk_wo_hash_key(0x01, 7);
        let p = store
            .prepare_commit(vec![(k.clone(), Some(b"payload-bytes".to_vec()))], 1, 1)
            .unwrap();
        let (m_bytes, run_id) = (p.manifest_bytes().to_vec(), p.manifest().runs[0].run_id);
        store.activate_committed(p);
        drop(store);

        let run_path = wo_dir.join(run_file_name(run_id));
        let original = fs::read(&run_path).unwrap();
        let footer_off = original.len() - RUN_FOOTER_LEN;
        let idx_off = u64_le(&original, footer_off) as usize;
        let bloom_off = u64_le(&original, footer_off + 16) as usize;
        let orphan = wo_dir.join("run_000777.dat");
        fs::write(&orphan, b"keep-on-corrupt").unwrap();

        for pos in [
            0usize,
            10,
            idx_off,
            bloom_off,
            bloom_off + 9, // non-structural Bloom bit -> caught exclusively by footer_crc32c
            footer_off,
            original.len() - 1,
        ] {
            let mut bad = original.clone();
            bad[pos] ^= 0x80;
            fs::write(&run_path, &bad).unwrap();
            assert!(matches!(
                WriteOnceStore::open(Some(dir.path()), Some(&m_bytes)),
                Err(StoreError::Corrupt(_))
            ));
            assert!(orphan.exists());
        }

        // Flip a byte strictly inside the value payload (non-structural -> caught exclusively by
        // the data-block CRC-32C check, not by record framing).
        let mut bad_data = original.clone();
        bad_data[RUN_HEADER_LEN + RECORD_HEADER_LEN + k.len()] ^= 0xFF;
        fs::write(&run_path, &bad_data).unwrap();
        let reopened = WriteOnceStore::open(Some(dir.path()), Some(&m_bytes)).unwrap();
        assert!(matches!(
            reopened.snapshot().get(&k),
            Err(StoreError::Corrupt(_))
        ));
        assert!(matches!(
            reopened.snapshot().range(&[], &[]).unwrap().next(),
            Some(Err(StoreError::Corrupt(_)))
        ));
    }

    struct UnknownLenIter<I>(I);
    impl<I: Iterator> Iterator for UnknownLenIter<I> {
        type Item = I::Item;
        fn next(&mut self) -> Option<Self::Item> {
            self.0.next()
        }
    }

    #[test]
    fn bulk_preload_sorted_run_streaming_bloom_fp_rate_and_ram_telemetry() {
        for exact_hint in [true, false] {
            let dir = ScratchDir::new("zenon_wo_bulk").unwrap();
            let store = WriteOnceStore::open(Some(dir.path()), None).unwrap();
            let n = 10_000u64;
            let rescans_before = store.bloom_rescans.load(Ordering::Relaxed);
            let m_bytes = if exact_hint {
                store
                    .bulk_preload_sorted_run(
                        WRITE_ONCE_MAX_LEVEL,
                        1,
                        n,
                        (0..n).map(|i| (mk_wo_hash_key(0x01, i), i.to_be_bytes().to_vec())),
                    )
                    .unwrap()
            } else {
                store
                    .bulk_preload_sorted_run(
                        WRITE_ONCE_MAX_LEVEL,
                        1,
                        n,
                        UnknownLenIter(
                            (0..n).map(|i| (mk_wo_hash_key(0x01, i), i.to_be_bytes().to_vec())),
                        ),
                    )
                    .unwrap()
            };
            let rescans_delta = store.bloom_rescans.load(Ordering::Relaxed) - rescans_before;
            assert_eq!(rescans_delta, u64::from(!exact_hint));
            let (bloom_b, idx_b) = store.ram_usage_bytes();
            assert!(bloom_b >= (n * WRITE_ONCE_BLOOM_BITS_PER_KEY / 8) as usize && idx_b > 0);
            drop(store);

            let reopened = WriteOnceStore::open(Some(dir.path()), Some(&m_bytes)).unwrap();
            let snap = reopened.snapshot();
            assert_eq!(snap.run_count(), 1);
            assert_eq!(snap.entry_count_estimate(), n);
            for i in [0u64, 1, 500, 4999, 9999] {
                assert_eq!(
                    snap.get(&mk_wo_hash_key(0x01, i)).unwrap(),
                    Some(Some(i.to_be_bytes().to_vec()))
                );
            }
            // 14-bit/key Bloom (`k = 10`) theoretical FP rate is ~0.12% (~12 / 10,000).
            let run = &snap.runs[0];
            let fps = (n..(2 * n))
                .filter(|&i| run.bloom.may_contain(&mk_wo_hash_key(0x01, i)))
                .count();
            assert!(fps < 50, "14-bit bloom FP rate too high: {fps}/10000");
            assert!(matches!(
                reopened.bulk_preload_sorted_run(
                    WRITE_ONCE_MAX_LEVEL,
                    1,
                    2,
                    vec![
                        (mk_wo_hash_key(0x05, 2), b"b".to_vec()),
                        (mk_wo_hash_key(0x05, 1), b"a".to_vec())
                    ]
                    .into_iter(),
                ),
                Err(StoreError::InvalidArgument(_))
            ));
            assert_eq!(reopened.run_count(), 1);
        }
    }

    #[test]
    fn prop_write_once_store_and_bidirectional_range_matches_model() {
        check_prop(
            "prop_write_once_store_and_bidirectional_range_matches_model",
            |g| {
                let persistent = g.bool();
                let dir = ScratchDir::new("zenon_wo_prop").map_err(|e| e.to_string())?;
                let root = persistent.then_some(dir.path());
                let mut store = WriteOnceStore::open(root, None).map_err(|e| e.to_string())?;
                let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
                let mut manifest_bytes: Option<Vec<u8>> = None;

                for step in 1..=(g.range_usize(1..=14) as u64) {
                    let n_ops = g.range_usize(0..=8);
                    let mut ops = Vec::with_capacity(n_ops);
                    for _ in 0..n_ops {
                        let key = mk_wo_hash_key(0x01, g.range_u64(0..=24));
                        let val = if g.bool() {
                            Some(g.bytes(0..=32))
                        } else {
                            None
                        };
                        ops.push((key, val));
                    }
                    let prep = store
                        .prepare_commit(ops.clone(), step, step)
                        .map_err(|e| e.to_string())?;
                    prop_assert!(prep.manifest().runs.len() <= WRITE_ONCE_MAX_RUNS);
                    if g.range_u64(0..=4) == 0 {
                        store.discard_uncommitted_after_commit_error(prep);
                    } else {
                        manifest_bytes = Some(prep.manifest_bytes().to_vec());
                        store.activate_committed(prep);
                        for (k, v) in ops {
                            match v {
                                Some(v) => {
                                    model.insert(k, v);
                                }
                                None => {
                                    model.remove(&k);
                                }
                            }
                        }
                    }
                    if persistent && g.range_u64(0..=3) == 0 {
                        drop(store);
                        store = WriteOnceStore::open(root, manifest_bytes.as_deref())
                            .map_err(|e| e.to_string())?;
                    }
                }

                let snap = store.snapshot();
                for id in 0..=25u64 {
                    let k = mk_wo_hash_key(0x01, id);
                    let got = match snap.get(&k).map_err(|e| e.to_string())? {
                        Some(Some(v)) => Some(v),
                        Some(None) | None => None,
                    };
                    prop_assert_eq!(got, model.get(&k).cloned());
                }

                let start = if g.bool() {
                    Vec::new()
                } else {
                    mk_wo_hash_key(0x01, g.range_u64(0..=26))
                };
                let end = if g.bool() {
                    Vec::new()
                } else {
                    mk_wo_hash_key(0x01, g.range_u64(0..=26))
                };
                let mut expected: VecDeque<(Vec<u8>, Vec<u8>)> = model
                    .iter()
                    .filter(|(k, _)| {
                        k.as_slice() >= start.as_slice()
                            && (end.is_empty() || k.as_slice() < end.as_slice())
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                let mut iter = snap.range(&start, &end).map_err(|e| e.to_string())?;
                loop {
                    let fwd = g.bool();
                    let got = if fwd { iter.next() } else { iter.next_back() };
                    let want = if fwd {
                        expected.pop_front()
                    } else {
                        expected.pop_back()
                    };
                    match (got, want) {
                        (None, None) => break,
                        (Some(Ok(gi)), Some(wi)) => prop_assert_eq!(gi, wi),
                        (go, wo) => return Err(format!("range mismatch: got={go:?}, want={wo:?}")),
                    }
                }
                Ok(())
            },
        );
    }

    #[test]
    fn prop_write_once_multiblock_bidirectional_range_matches_model() {
        // N27: Multi-block (>= 6 4 KiB blocks/run) bidirectional interleaved range parity across
        // BOTH File and Memory with puts, overwrites, tombstones, and re-puts!
        for persistent in [false, true] {
            let dir = ScratchDir::new("zenon_wo_multiblk").unwrap();
            let root = persistent.then_some(dir.path());
            let store = WriteOnceStore::open(root, None).unwrap();
            let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();

            // Run 1: 280 keys with 100B values -> ~39 KB -> >= 9 4 KiB blocks!
            let base: Vec<(Vec<u8>, Vec<u8>)> = (0u64..280)
                .map(|i| {
                    let k = mk_wo_hash_key(0x01, i * 2);
                    let mut v = vec![(i & 0xFF) as u8; 100];
                    v[..8].copy_from_slice(&i.to_be_bytes());
                    model.insert(k.clone(), v.clone());
                    (k, v)
                })
                .collect();
            let _ = store
                .bulk_preload_sorted_run(WRITE_ONCE_MAX_LEVEL, 1, 1, base.into_iter())
                .unwrap();
            assert!(
                store.snapshot().runs[0].index.slots.len() >= 6,
                "expected >= 6 blocks in base run, got {}",
                store.snapshot().runs[0].index.slots.len()
            );

            // Run 2 (tier 2, 160 ops): overwrites, tombstones, and odd-numbered fresh keys.
            let mut r2_ops = Vec::new();
            for i in 0u64..160 {
                if i.is_multiple_of(3) {
                    let k = mk_wo_hash_key(0x01, i * 2);
                    r2_ops.push((k.clone(), None));
                    model.remove(&k);
                } else if i.is_multiple_of(2) {
                    let k = mk_wo_hash_key(0x01, i * 2);
                    let v = vec![0xEE; 100];
                    r2_ops.push((k.clone(), Some(v.clone())));
                    model.insert(k, v);
                } else {
                    let k = mk_wo_hash_key(0x01, i * 2 + 1);
                    let v = vec![0xCC; 100];
                    r2_ops.push((k.clone(), Some(v.clone())));
                    model.insert(k, v);
                }
            }
            let p2 = store.prepare_commit(r2_ops, 2, 2).unwrap();
            store.activate_committed(p2);

            // Run 3 (tier 1, 20 ops): re-put previously tombstoned keys across block boundaries.
            let mut r3_ops = Vec::new();
            for i in (0u64..60).step_by(3) {
                let k = mk_wo_hash_key(0x01, i * 2);
                let v = vec![0x77; 100];
                r3_ops.push((k.clone(), Some(v.clone())));
                model.insert(k, v);
            }
            let p3 = store.prepare_commit(r3_ops, 3, 3).unwrap();
            store.activate_committed(p3);

            let snap = store.snapshot();
            assert!(snap.run_count() >= 2);
            check_prop(
                "prop_write_once_multiblock_bidirectional_range_matches_model",
                |g| {
                    let start = if g.bool() {
                        Vec::new()
                    } else {
                        mk_wo_hash_key(0x01, g.range_u64(0..=580))
                    };
                    let end = if g.bool() {
                        Vec::new()
                    } else {
                        mk_wo_hash_key(0x01, g.range_u64(0..=580))
                    };
                    let mut expected: VecDeque<(Vec<u8>, Vec<u8>)> = model
                        .iter()
                        .filter(|(k, _)| {
                            k.as_slice() >= start.as_slice()
                                && (end.is_empty() || k.as_slice() < end.as_slice())
                        })
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    let mut iter = snap.range(&start, &end).map_err(|e| e.to_string())?;
                    loop {
                        let fwd = g.bool();
                        let got = if fwd { iter.next() } else { iter.next_back() };
                        let want = if fwd {
                            expected.pop_front()
                        } else {
                            expected.pop_back()
                        };
                        match (got, want) {
                            (None, None) => break,
                            (Some(Ok(gi)), Some(wi)) => prop_assert_eq!(gi, wi),
                            (go, wo) => {
                                return Err(format!("multiblock mismatch: got={go:?}, want={wo:?}"))
                            }
                        }
                    }
                    Ok(())
                },
            );
        }
    }
}
