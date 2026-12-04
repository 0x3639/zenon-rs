//! Account-block SHA3-256 Proof-of-Work verification, target computation, and nonce mining.
//!
//! 1:1 mechanical port of Go `pow/pow.go` (including PR #346's unsigned post-DP target vs
//! signed-`int64` legacy target and zero-difficulty `[0u8; 8]` target guard), using stack-only
//! `u128`/`i128`/`I512` arithmetic with zero heap allocations.

use zenon_common::crypto;
use zenon_common::math::I512;
use zenon_common::types::{Address, Hash, HASH_SIZE};
use zenon_nom::{AccountBlock, Nonce, NONCE_SIZE};

/// Byte length of the preimage hashed during PoW (`nonce[8] || data_hash[32]`).
const POW_PREIMAGE_LEN: usize = NONCE_SIZE + HASH_SIZE;

/// Computes the 32-byte PoW data hash binding work to one account-chain position:
/// `SHA3_256(address[20] || previous_hash[32])`.
#[inline]
pub fn get_data_hash(address: Address, previous_hash: Hash) -> Hash {
    Hash::from_parts(&[address.bytes(), previous_hash.bytes()])
}

/// Returns the data hash that an [`AccountBlock`]'s proof-of-work is computed over:
/// `SHA3_256(block.address[20] || block.previous_hash[32])` (`pow.GetAccountBlockHash`).
#[inline]
pub fn get_account_block_hash(block: &AccountBlock) -> Hash {
    get_data_hash(block.address, block.previous_hash)
}

/// Encodes `i` as 8 bytes in little-endian order (`pow.Uint64ToByteArray`), the byte ordering
/// expected by the proof-of-work threshold comparison.
#[inline]
pub const fn uint64_to_byte_array(i: u64) -> [u8; 8] {
    i.to_le_bytes()
}

/// Returns the post-Dynamic-Plasma acceptance threshold for `difficulty` as
/// `2^64 - (2^64 / difficulty)` using unsigned arithmetic across the full `u64` range.
///
/// Difficulty `0` yields `0` without dividing by zero (matching Go `pow.getTargetByDifficulty`).
#[inline]
pub const fn get_threshold_by_difficulty(difficulty: u64) -> u64 {
    if difficulty == 0 {
        return 0;
    }
    let two_pow_64: u128 = 1u128 << 64;
    let y = two_pow_64 / (difficulty as u128);
    (two_pow_64 - y) as u64
}

/// Fixed-width signed counterpart of [`get_threshold_by_difficulty`] matching Go
/// `pow.GetThresholdByDifficulty(*big.Int)`: `low64(|2^64 - Quo(2^64, difficulty)|)` using
/// truncating division (`I512::trunc_div`) and magnitude-only low-64-bit wraparound
/// ([`I512::low_u64`], `docs/NUMERIC_BOUNDS.md` Sites #51–#54).
///
/// # Panics
/// Panics on division by zero when `difficulty` is zero (matching Go `pow.GetThresholdByDifficulty`).
pub fn get_threshold_by_difficulty_big(difficulty: &I512) -> u64 {
    assert!(
        !difficulty.is_zero(),
        "division by zero: difficulty must be non-zero"
    );
    let two_pow_64 = I512::from_i128(1i128 << 64);
    let y = two_pow_64
        .trunc_div(*difficulty)
        .expect("difficulty is non-zero");
    let x = two_pow_64
        .checked_sub(y)
        .expect("2^64 - Quo(2^64, d) fits in I512");
    x.low_u64()
}

/// Returns the v0.0.10-alphanet legacy acceptance threshold for `difficulty`, replicating Go's
/// signed `int64(difficulty)` wraparound, truncating division (`Quo`), and magnitude-only
/// low-64-bit truncation (`PR #346`, `docs/NUMERIC_BOUNDS.md` Sites #59–#62):
/// `low64(|2^64 - Quo(2^64, int64(difficulty))|)`.
///
/// Agrees identically with [`get_threshold_by_difficulty`] for all `difficulty < 2^63`, and
/// returns `0` for `difficulty == 0`. Exists solely to verify historical in-momentum blocks
/// acknowledged before `DynamicPlasmaSpork`.
#[inline]
pub const fn get_threshold_by_difficulty_legacy(difficulty: u64) -> u64 {
    if difficulty == 0 {
        return 0;
    }
    let two_pow_64: i128 = 1i128 << 64;
    let signed_difficulty = (difficulty as i64) as i128;
    // Rust `i128` `/` truncates toward zero (Go `big.Int.Quo`); `x` lies in `[0, 2^65]`.
    let y = two_pow_64 / signed_difficulty;
    let x = two_pow_64 - y;
    x.unsigned_abs() as u64
}

/// Returns the 8-byte little-endian post-DP PoW target for `difficulty`
/// (`pow.getTargetByDifficulty`). Difficulty `0` returns `[0u8; 8]`.
#[inline]
pub const fn get_target_by_difficulty(difficulty: u64) -> [u8; 8] {
    uint64_to_byte_array(get_threshold_by_difficulty(difficulty))
}

/// Returns the 8-byte little-endian v0.0.10-alphanet legacy PoW target for `difficulty`
/// (`pow.getTargetByDifficultyLegacy`, PR #346). Difficulty `0` returns `[0u8; 8]`.
#[inline]
pub const fn get_target_by_difficulty_legacy(difficulty: u64) -> [u8; 8] {
    uint64_to_byte_array(get_threshold_by_difficulty_legacy(difficulty))
}

/// Computes the first 8 bytes of `SHA3_256(nonce[8] || data_hash[32])` (`pow.hashWithNonce`).
#[inline]
pub fn hash_with_nonce(data_hash: Hash, nonce: &[u8; NONCE_SIZE]) -> [u8; 8] {
    let mut calc = [0u8; POW_PREIMAGE_LEN];
    calc[..NONCE_SIZE].copy_from_slice(nonce);
    calc[NONCE_SIZE..].copy_from_slice(data_hash.bytes());
    let digest = crypto::hash_bytes(&calc);
    [
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ]
}

/// Compares two 8-byte little-endian PoW digests/targets, returning `true` iff `x >= y`
/// (`pow.greaterDifficulty`).
#[inline]
pub const fn greater_difficulty(x: &[u8; 8], y: &[u8; 8]) -> bool {
    u64::from_le_bytes(*x) >= u64::from_le_bytes(*y)
}

/// Reports whether `nonce` satisfies the post-DP unsigned PoW target for `(data_hash, difficulty)`.
#[inline]
pub fn check_pow_nonce_raw(data_hash: Hash, difficulty: u64, nonce: &Nonce) -> bool {
    let target = get_target_by_difficulty(difficulty);
    let calc = hash_with_nonce(data_hash, &nonce.data);
    greater_difficulty(&calc, &target)
}

/// Reports whether `nonce` satisfies the v0.0.10-alphanet legacy PoW target for
/// `(data_hash, difficulty)` (PR #346).
#[inline]
pub fn check_pow_nonce_legacy_raw(data_hash: Hash, difficulty: u64, nonce: &Nonce) -> bool {
    let target = get_target_by_difficulty_legacy(difficulty);
    let calc = hash_with_nonce(data_hash, &nonce.data);
    greater_difficulty(&calc, &target)
}

/// Reports whether `block.nonce` is a valid proof-of-work for `block.difficulty` under the
/// unsigned post-DP target calculation (`pow.CheckPoWNonce`).
#[inline]
pub fn check_pow_nonce(block: &AccountBlock) -> bool {
    check_pow_nonce_raw(
        get_account_block_hash(block),
        block.difficulty,
        &block.nonce,
    )
}

/// Reports whether `block.nonce` satisfies the v0.0.10-alphanet legacy target calculation that
/// converted `difficulty` through `int64` (`pow.CheckPoWNonceLegacy`, PR #346).
///
/// Agrees with [`check_pow_nonce`] for all `difficulty < 2^63` and exists solely to verify
/// historical in-momentum blocks acknowledged before `DynamicPlasmaSpork`.
#[inline]
pub fn check_pow_nonce_legacy(block: &AccountBlock) -> bool {
    check_pow_nonce_legacy_raw(
        get_account_block_hash(block),
        block.difficulty,
        &block.nonce,
    )
}

/// Increments a little-endian nonce byte slice in place with wraparound (`pow.quickInc`
/// bounded strictly to the 8-byte nonce so `data_hash` is never mutated).
#[inline]
fn quick_inc(nonce: &mut [u8]) {
    for byte in nonce.iter_mut() {
        *byte = byte.wrapping_add(1);
        if *byte != 0 {
            return;
        }
    }
}

/// Mines an 8-byte [`Nonce`] starting from `start_nonce` (incremented little-endian) whose
/// `SHA3_256(nonce || data_hash)[0..8]` meets the threshold for `difficulty`.
///
/// Deterministic counterpart of [`get_pow_nonce`].
pub fn get_pow_nonce_from_seed(
    difficulty: u64,
    data_hash: Hash,
    start_nonce: [u8; NONCE_SIZE],
) -> Nonce {
    let threshold = get_threshold_by_difficulty(difficulty);
    let mut calc = [0u8; POW_PREIMAGE_LEN];
    calc[..NONCE_SIZE].copy_from_slice(&start_nonce);
    calc[NONCE_SIZE..].copy_from_slice(data_hash.bytes());
    loop {
        let digest = crypto::hash_bytes(&calc);
        let digest_u64 = u64::from_le_bytes([
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        ]);
        if digest_u64 >= threshold {
            let mut out = [0u8; NONCE_SIZE];
            out.copy_from_slice(&calc[..NONCE_SIZE]);
            return Nonce::new(out);
        }
        quick_inc(&mut calc[..NONCE_SIZE]);
    }
}

/// Mines and returns an 8-byte [`Nonce`] whose `SHA3_256(nonce || data_hash)` meets the threshold
/// for `difficulty`, seeded from the OS CSPRNG (`pow.GetPoWNonce`).
pub fn get_pow_nonce(difficulty: u64, data_hash: Hash) -> Nonce {
    let mut start = [0u8; NONCE_SIZE];
    crypto::fill_random_bytes(&mut start).expect("OS CSPRNG unavailable for PoW nonce");
    get_pow_nonce_from_seed(difficulty, data_hash, start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_abi::constants::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK;
    use zenon_testkit::{check_prop, prop_assert, prop_assert_eq};

    /// Port of Go `TestGetTargetByDifficulty_MatchesThreshold`:
    /// `get_target_by_difficulty` must agree with `get_threshold_by_difficulty_big`.
    #[test]
    fn get_target_by_difficulty_matches_threshold() {
        let difficulties: [u64; 9] = [
            1,
            2,
            1_000,
            MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK,
            i64::MAX as u64,
            (i64::MAX as u64) + 1,
            u64::MAX / 2,
            u64::MAX - 1,
            u64::MAX,
        ];

        assert_eq!(get_target_by_difficulty(0), [0u8; 8]);
        assert_eq!(get_threshold_by_difficulty(0), 0);

        for difficulty in difficulties {
            let target = get_target_by_difficulty(difficulty);
            let expected = get_threshold_by_difficulty_big(&I512::from_u64(difficulty));

            let mut got = 0u64;
            for i in (0..8).rev() {
                got = (got << 8) | u64::from(target[i]);
            }

            assert_eq!(
                got, expected,
                "difficulty {difficulty}: target {got}, threshold {expected}"
            );
            assert_eq!(got, get_threshold_by_difficulty(difficulty));
        }
    }

    /// Port of Go `TestGetTargetByDifficulty_Monotonic`:
    /// target is monotonic in difficulty over the whole `u64` range.
    #[test]
    fn get_target_by_difficulty_monotonic() {
        let difficulties: [u64; 8] = [
            0,
            1,
            1_000,
            MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK,
            (i64::MAX as u64) - 1,
            i64::MAX as u64,
            (i64::MAX as u64) + 1,
            u64::MAX,
        ];

        let mut previous = 0u64;
        for difficulty in difficulties {
            let target = get_target_by_difficulty(difficulty);
            let got = u64::from_le_bytes(target);
            assert!(
                got >= previous,
                "difficulty {difficulty} produced target {got}, lower than {previous}"
            );
            previous = got;
        }
    }

    /// Port of Go `TestCheckPoWNonce_HighDifficultyRejectsArbitraryNonces`.
    #[test]
    fn check_pow_nonce_high_difficulty_rejects_arbitrary_nonces() {
        let difficulties: [u64; 3] = [(i64::MAX as u64) + 1, u64::MAX / 2, u64::MAX];

        for difficulty in difficulties {
            let mut accepted = 0usize;
            for i in 0u16..512 {
                let mut block = AccountBlock {
                    difficulty,
                    ..Default::default()
                };
                block.nonce.data[0] = i as u8;
                block.nonce.data[1] = (i >> 8) as u8;
                if check_pow_nonce(&block) {
                    accepted += 1;
                }
            }
            assert_eq!(
                accepted, 0,
                "difficulty {difficulty} accepted {accepted}/512 arbitrary nonces"
            );
        }
    }

    /// Port of Go `TestGetTargetByDifficulty_GoldenVectors`.
    #[test]
    fn get_target_by_difficulty_golden_vectors() {
        let cases: [(&str, u64, u64, u64); 7] = [
            ("zero", 0, 0, 0),
            ("one", 1, 0, 0),
            (
                "legacy_max_difficulty",
                141_750_000,
                18_446_743_943_573_790_955,
                18_446_743_943_573_790_955,
            ),
            ("max_int64", (1u64 << 63) - 1, u64::MAX - 1, u64::MAX - 1),
            ("two_pow_63", 1u64 << 63, u64::MAX - 1, 2),
            ("max_uint64_minus_1", u64::MAX - 1, u64::MAX, 1u64 << 63),
            ("max_uint64", u64::MAX, u64::MAX, 0),
        ];

        for (name, difficulty, want_unsigned, want_legacy) in cases {
            let unsigned_target = get_target_by_difficulty(difficulty);
            let got_unsigned = u64::from_le_bytes(unsigned_target);
            assert_eq!(
                got_unsigned, want_unsigned,
                "{name}: unsigned target({difficulty}) = {got_unsigned}, want {want_unsigned}"
            );

            let legacy_target = get_target_by_difficulty_legacy(difficulty);
            let got_legacy = u64::from_le_bytes(legacy_target);
            assert_eq!(
                got_legacy, want_legacy,
                "{name}: legacy target({difficulty}) = {got_legacy}, want {want_legacy}"
            );

            // Cross-check against I512 trunc_div + low_u64 for non-zero difficulty.
            if difficulty > 0 {
                let expected_big =
                    get_threshold_by_difficulty_big(&I512::from_i64(difficulty as i64));
                assert_eq!(got_legacy, expected_big);
            }
        }
    }

    /// Port of Go `TestCheckPoWNonce_VsLegacy_GoldenVectors`.
    #[test]
    fn check_pow_nonce_vs_legacy_golden_vectors() {
        // Below 2^63, check_pow_nonce and check_pow_nonce_legacy must agree identically.
        for difficulty in [0u64, 1, 141_750_000, (1u64 << 63) - 1] {
            for i in 0u64..64 {
                let block = AccountBlock {
                    difficulty,
                    nonce: Nonce::new(i.to_le_bytes()),
                    ..Default::default()
                };
                assert_eq!(
                    check_pow_nonce(&block),
                    check_pow_nonce_legacy(&block),
                    "difficulty {difficulty} nonce {i}"
                );
            }
        }

        // At 2^63 (legacy target = 2): a digest in [2, 2^64-3] fails unsigned and passes legacy.
        {
            let mut block = AccountBlock {
                difficulty: 1u64 << 63,
                ..Default::default()
            };
            let data_hash = get_account_block_hash(&block);
            let mut found = false;
            for i in 0u64..1024 {
                block.nonce = Nonce::new(i.to_le_bytes());
                let digest = u64::from_le_bytes(hash_with_nonce(data_hash, &block.nonce.data));
                if (2..u64::MAX - 1).contains(&digest) {
                    found = true;
                    break;
                }
            }
            assert!(found, "failed to find nonce for 2^63 test");
            assert!(!check_pow_nonce(&block));
            assert!(check_pow_nonce_legacy(&block));
        }

        // At 2^64 - 2 (legacy target = 2^63): digests >= 2^63 pass legacy (fail unsigned),
        // while digests < 2^63 fail both.
        {
            let mut block = AccountBlock {
                difficulty: u64::MAX - 1,
                ..Default::default()
            };
            let data_hash = get_account_block_hash(&block);
            let mut found_high = false;
            let mut found_low = false;
            for i in 0u64..1024 {
                if found_high && found_low {
                    break;
                }
                block.nonce = Nonce::new(i.to_le_bytes());
                let digest = u64::from_le_bytes(hash_with_nonce(data_hash, &block.nonce.data));
                if ((1u64 << 63)..u64::MAX).contains(&digest) && !found_high {
                    found_high = true;
                    assert!(!check_pow_nonce(&block));
                    assert!(check_pow_nonce_legacy(&block));
                }
                if digest < (1u64 << 63) && !found_low {
                    found_low = true;
                    assert!(!check_pow_nonce(&block));
                    assert!(!check_pow_nonce_legacy(&block));
                }
            }
            assert!(
                found_high && found_low,
                "failed to find both high ({found_high}) and low ({found_low}) digests for 2^64-2"
            );
        }

        // At 2^64 - 1 (legacy target = 0): every digest passes legacy while failing unsigned
        // (except all-ones digest).
        {
            let mut block = AccountBlock {
                difficulty: u64::MAX,
                ..Default::default()
            };
            let data_hash = get_account_block_hash(&block);
            let mut found = false;
            for i in 0u64..1024 {
                block.nonce = Nonce::new(i.to_le_bytes());
                let digest = u64::from_le_bytes(hash_with_nonce(data_hash, &block.nonce.data));
                if digest < u64::MAX {
                    found = true;
                    break;
                }
            }
            assert!(found, "failed to find nonce for 2^64-1 test");
            assert!(!check_pow_nonce(&block));
            assert!(check_pow_nonce_legacy(&block));
        }
    }

    #[test]
    fn get_pow_nonce_and_deterministic_seed_roundtrip() {
        let mut block = AccountBlock {
            address: Address::parse_panic("z1qqdt06lnwz57x38rwlyutcx5wgrtl0ynkfe3kv"),
            previous_hash: Hash::new(b"pow-roundtrip"),
            difficulty: 256,
            ..Default::default()
        };
        let data_hash = get_account_block_hash(&block);

        // Deterministic mining from zero seed and from wraparound boundary [0xff; 8].
        let nonce_zero = get_pow_nonce_from_seed(block.difficulty, data_hash, [0u8; 8]);
        block.nonce = nonce_zero;
        assert!(check_pow_nonce(&block));

        let nonce_wrap = get_pow_nonce_from_seed(block.difficulty, data_hash, [0xffu8; 8]);
        block.nonce = nonce_wrap;
        assert!(check_pow_nonce(&block));

        // CSPRNG-seeded mining.
        let nonce_rng = get_pow_nonce(block.difficulty, data_hash);
        block.nonce = nonce_rng;
        assert!(check_pow_nonce(&block));

        // Zero difficulty immediately accepts the seed nonce.
        let nonce_d0 = get_pow_nonce_from_seed(0, data_hash, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(nonce_d0.data, [1, 2, 3, 4, 5, 6, 7, 8]);
        block.difficulty = 0;
        block.nonce = nonce_d0;
        assert!(check_pow_nonce(&block));
    }

    #[test]
    fn quick_inc_carry_and_wrap() {
        let mut a = [0u8; 8];
        quick_inc(&mut a);
        assert_eq!(a, [1, 0, 0, 0, 0, 0, 0, 0]);

        let mut b = [0xff, 0, 0, 0, 0, 0, 0, 0];
        quick_inc(&mut b);
        assert_eq!(b, [0, 1, 0, 0, 0, 0, 0, 0]);

        let mut c = [0xff; 8];
        quick_inc(&mut c);
        assert_eq!(c, [0; 8]);
    }

    #[test]
    fn threshold_big_handles_above_u64_and_negative() {
        // Difficulty > 2^64: 2^64 / d == 0 -> x = 2^64 -> low64 == 0.
        let huge = I512::from_i128(1i128 << 65);
        assert_eq!(get_threshold_by_difficulty_big(&huge), 0);

        // Negative difficulty matches Go GetThresholdByDifficulty on negative big.Int.
        assert_eq!(get_threshold_by_difficulty_big(&I512::from_i64(-1)), 0);
        assert_eq!(
            get_threshold_by_difficulty_big(&I512::from_i64(-2)),
            1u64 << 63
        );
        // Negative non-multiple (-3): Quo(2^64, -3) = -6148914691236517205 ->
        // low64(2^64 - (-6148914691236517205)) = 6148914691236517205.
        assert_eq!(
            get_threshold_by_difficulty_big(&I512::from_i64(-3)),
            ((1u128 << 64) / 3) as u64
        );
        assert_eq!(
            get_threshold_by_difficulty_legacy(u64::MAX - 2),
            ((1u128 << 64) / 3) as u64
        );
    }

    #[test]
    #[should_panic(expected = "division by zero")]
    fn threshold_big_panics_on_zero() {
        let _ = get_threshold_by_difficulty_big(&I512::ZERO);
    }

    /// BUG_CATALOG RS-21 & #3 (PR #346): PoW threshold monotonicity over full `u64`, exact
    /// post-DP vs legacy agreement for `d < 2^63`, exact Bend `Pow.target_legacy` closed form
    /// `floor(2^64 / (2^64 - d)) mod 2^64` for `d >= 2^63`, and `I512::trunc_div` parity.
    #[test]
    fn prop_pow_threshold_monotonic_and_pr346_boundary_parity() {
        check_prop(
            "prop_pow_threshold_monotonic_and_pr346_boundary_parity",
            |g| {
                let gen_diff = |g: &mut zenon_testkit::Gen| -> u64 {
                    match g.range_u64(0..=5) {
                        0 => 0,
                        1 => g.range_u64(1..=64),
                        2 => (1u64 << 63) - g.range_u64(1..=16),
                        3 => (1u64 << 63) + g.range_u64(0..=16),
                        4 => u64::MAX - g.range_u64(0..=16),
                        _ => g.u64(),
                    }
                };
                let d1 = gen_diff(g);
                let d2 = gen_diff(g);
                let (lo, hi) = if d1 <= d2 { (d1, d2) } else { (d2, d1) };

                let t_lo = get_threshold_by_difficulty(lo);
                let t_hi = get_threshold_by_difficulty(hi);
                prop_assert!(t_lo <= t_hi);

                for d in [lo, hi] {
                    let unsigned = get_threshold_by_difficulty(d);
                    let legacy = get_threshold_by_difficulty_legacy(d);
                    if d == 0 {
                        prop_assert_eq!(unsigned, 0);
                        prop_assert_eq!(legacy, 0);
                    } else {
                        prop_assert_eq!(
                            unsigned,
                            get_threshold_by_difficulty_big(&I512::from_u64(d))
                        );
                        prop_assert_eq!(
                            legacy,
                            get_threshold_by_difficulty_big(&I512::from_i64(d as i64))
                        );
                        if d < (1u64 << 63) {
                            prop_assert_eq!(unsigned, legacy);
                        } else {
                            // Matches Bend `plasma.bend::Pow.target_legacy.hi`:
                            // `floor(2^64 / (2^64 - d)) mod 2^64` strictly < unsigned (`>= u64::MAX - 1`).
                            let space: u128 = 1u128 << 64;
                            let bend_legacy = ((space / (space - u128::from(d))) % space) as u64;
                            prop_assert_eq!(legacy, bend_legacy);
                            prop_assert!(legacy < unsigned);
                        }
                    }
                }
                Ok(())
            },
        );
    }
}
