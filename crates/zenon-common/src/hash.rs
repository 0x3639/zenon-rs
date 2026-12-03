//! Hash-flooding-safe hashers split strictly between network-reachable maps and trusted
//! internal maps (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §3.3.9, Correction C6).
//!
//! - **ALL peer-keyed and network-reachable maps** (P2P `PeerSet`, `BroadcastQueue` known-hash
//!   LRUs, `Downloader` rings, `rejected_candidates`, `AccountPool` mempool maps, RPC
//!   subscription/session tables, `NodeDb`/`PeerDb`, and per-thread raw-32B `VerifyingKey` LRU)
//!   MUST use [`PeerBuildHasher`] (`std::collections::hash_map::RandomState`, SipHash-1-3).
//! - **Trusted internal maps** (`HotStateCache` shard keys, `FlatOverlay` open-addressed index)
//!   use [`InternalBuildHasher`] / [`WyHash64`] with **all 4 secret words (`[u64; 4]`) randomized
//!   once per process from OS entropy (`getrandom::fill`)** — never static public WyHash constants!

#![forbid(unsafe_code)]

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::OnceLock;

/// Mandatory SipHash-1-3 [`BuildHasher`] for ALL peer-keyed and network-reachable maps (C6).
pub type PeerBuildHasher = RandomState;

/// HashMap keyed by untrusted or network-reachable keys (SipHash-1-3 via `RandomState`).
pub type PeerHashMap<K, V> = HashMap<K, V, PeerBuildHasher>;

/// HashSet containing untrusted or network-reachable keys (SipHash-1-3 via `RandomState`).
pub type PeerHashSet<K> = HashSet<K, PeerBuildHasher>;

/// HashMap keyed by trusted internal keys using per-process OS-randomized [`WyHash64`].
pub type InternalHashMap<K, V> = HashMap<K, V, InternalBuildHasher>;

/// HashSet containing trusted internal keys using per-process OS-randomized [`WyHash64`].
pub type InternalHashSet<K> = HashSet<K, InternalBuildHasher>;

/// Public WyHash default constants (explicitly avoided when generating per-process secrets,
/// and targeted by the C6 collision-resistance regression test).
pub const DEFAULT_WYHASH_SECRETS: [u64; 4] = [
    0xa076_1d64_78bd_642f,
    0xe703_7ed1_a0b4_28db,
    0x8ebc_6af0_9c88_c6e3,
    0x5899_65cc_7537_4cc3,
];

static PROCESS_WYHASH_SECRET: OnceLock<[u64; 4]> = OnceLock::new();

#[inline]
const fn wymum(a: u64, b: u64) -> u64 {
    let r = (a as u128) * (b as u128);
    (r as u64) ^ ((r >> 64) as u64)
}

#[inline]
const fn read_u64_le(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

#[inline]
const fn read_u32_le(bytes: &[u8], offset: usize) -> u64 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ]) as u64
}

/// Conditions a raw 64-bit OS entropy word into a well-mixed odd secret guaranteed distinct
/// from `0` and from [`DEFAULT_WYHASH_SECRETS`].
fn condition_secret_word(mut w: u64, lane: usize) -> u64 {
    // SplitMix64 avalanche + force odd with high bit mixing.
    w = w.wrapping_add(0x9e37_79b9_7f4a_7c15u64.wrapping_mul((lane as u64) + 1));
    w = (w ^ (w >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    w = (w ^ (w >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    w ^= w >> 31;
    w |= 1;
    if w == 0 || DEFAULT_WYHASH_SECRETS.contains(&w) {
        w ^= 0x55aa_55aa_55aa_55aa;
        w |= 1;
    }
    w
}

/// Generates a fresh 4-word secret from OS entropy (`getrandom::fill`).
pub fn generate_random_secret() -> [u64; 4] {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).expect("OS CSPRNG unavailable for WyHash64 secret");
    [
        condition_secret_word(read_u64_le(&raw, 0), 0),
        condition_secret_word(read_u64_le(&raw, 8), 1),
        condition_secret_word(read_u64_le(&raw, 16), 2),
        condition_secret_word(read_u64_le(&raw, 24), 3),
    ]
}

/// Returns the process-wide 4-word OS-randomized WyHash64 secret (initialized once).
#[inline]
pub fn process_wyhash_secret() -> [u64; 4] {
    *PROCESS_WYHASH_SECRET.get_or_init(generate_random_secret)
}

/// Fast 64-bit WyHash-family hasher parameterized by a full 4-word per-process random secret
/// (`secret[0..4]`) for trusted internal maps (`HotStateCache`, `FlatOverlay`).
#[derive(Debug, Clone)]
pub struct WyHash64 {
    seed: u64,
    secret: [u64; 4],
    total_len: u64,
}

impl WyHash64 {
    /// Creates a new hasher seeded with the process-wide OS-randomized 4-word secret.
    #[inline]
    #[must_use]
    pub fn new() -> Self {
        Self::with_secret(process_wyhash_secret())
    }

    /// Creates a new hasher with an explicit 4-word secret.
    #[inline]
    #[must_use]
    pub const fn with_secret(secret: [u64; 4]) -> Self {
        let seed = wymum(secret[0], secret[1]);
        Self {
            seed,
            secret,
            total_len: 0,
        }
    }

    /// One-shot hash of a byte slice using `secret`.
    #[inline]
    #[must_use]
    pub fn hash_bytes_with_secret(bytes: &[u8], secret: [u64; 4]) -> u64 {
        let mut h = Self::with_secret(secret);
        h.write(bytes);
        h.finish()
    }
}

impl Default for WyHash64 {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher for WyHash64 {
    #[inline]
    fn finish(&self) -> u64 {
        wymum(self.seed ^ self.secret[3], self.total_len ^ self.secret[2])
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let len = bytes.len();
        self.total_len = self.total_len.wrapping_add(len as u64);
        let s = self.secret;
        let mut seed = self.seed;
        let mut offset = 0usize;

        while offset + 16 <= len {
            let a = read_u64_le(bytes, offset);
            let b = read_u64_le(bytes, offset + 8);
            seed = wymum(a ^ s[1], b ^ seed);
            offset += 16;
        }

        let rem = len - offset;
        let (a, b) = if rem >= 8 {
            (read_u64_le(bytes, offset), read_u64_le(bytes, len - 8))
        } else if rem >= 4 {
            (read_u32_le(bytes, offset), read_u32_le(bytes, len - 4))
        } else if rem > 0 {
            let a = (u64::from(bytes[offset]) << 16)
                | (u64::from(bytes[offset + (rem >> 1)]) << 8)
                | u64::from(bytes[len - 1]);
            (a, 0)
        } else {
            (0, 0)
        };

        self.seed = wymum(a ^ s[1], b ^ seed ^ (rem as u64));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.total_len = self.total_len.wrapping_add(8);
        self.seed = wymum(i ^ self.secret[1], self.seed ^ self.secret[2]);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}

/// [`BuildHasher`] producing [`WyHash64`] instances backed by a 4-word OS-randomized secret.
#[derive(Debug, Clone, Copy)]
pub struct InternalBuildHasher {
    secret: [u64; 4],
}

impl InternalBuildHasher {
    /// Creates a builder sharing the process-wide OS-randomized 4-word secret.
    #[inline]
    #[must_use]
    pub fn new() -> Self {
        Self {
            secret: process_wyhash_secret(),
        }
    }

    /// Creates a builder with a freshly drawn independent 4-word OS-random secret.
    #[inline]
    #[must_use]
    pub fn random() -> Self {
        Self {
            secret: generate_random_secret(),
        }
    }

    /// Creates a builder with an explicit 4-word secret (for deterministic tests).
    #[inline]
    #[must_use]
    pub const fn with_secret(secret: [u64; 4]) -> Self {
        Self { secret }
    }
}

impl Default for InternalBuildHasher {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl BuildHasher for InternalBuildHasher {
    type Hasher = WyHash64;

    #[inline]
    fn build_hasher(&self) -> WyHash64 {
        WyHash64::with_secret(self.secret)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn c6_wyhash_secret1_zero_multiply_family_does_not_collide() {
        // Construct adversarial keys whose first 8 bytes equal DEFAULT_WYHASH_SECRETS[1]
        // (the known WyHash `a ^ secret[1] == 0` zero-multiply collision family!).
        let target_prefix = DEFAULT_WYHASH_SECRETS[1].to_le_bytes();
        let keys: Vec<[u8; 16]> = (0u64..256)
            .map(|i| {
                let mut k = [0u8; 16];
                k[..8].copy_from_slice(&target_prefix);
                k[8..16].copy_from_slice(&i.to_le_bytes());
                k
            })
            .collect();

        // 1. PeerBuildHasher (RandomState / SipHash-1-3) produces 256 distinct hashes.
        let peer_bh = PeerBuildHasher::new();
        let peer_hashes: HashSet<u64> = keys
            .iter()
            .map(|k| {
                let mut h = peer_bh.build_hasher();
                h.write(k);
                h.finish()
            })
            .collect();
        assert_eq!(peer_hashes.len(), 256);

        // 2. Process-randomized InternalBuildHasher produces 256 distinct hashes (secret[1] != default).
        let proc_secret = process_wyhash_secret();
        for w in proc_secret {
            assert!(!DEFAULT_WYHASH_SECRETS.contains(&w));
            assert_eq!(w & 1, 1);
        }
        let int_bh = InternalBuildHasher::new();
        let int_hashes: HashSet<u64> = keys
            .iter()
            .map(|k| {
                let mut h = int_bh.build_hasher();
                h.write(k);
                h.finish()
            })
            .collect();
        assert_eq!(int_hashes.len(), 256);

        // 3. Two independent random-secret instances hash the same adversarial key differently.
        let inst_a = InternalBuildHasher::random();
        let inst_b = InternalBuildHasher::random();
        let mut ha = inst_a.build_hasher();
        ha.write(&keys[0]);
        let mut hb = inst_b.build_hasher();
        hb.write(&keys[0]);
        assert_ne!(ha.finish(), hb.finish());
    }
}
