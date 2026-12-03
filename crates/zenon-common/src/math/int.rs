//! Fixed-width signed magnitude integers (`Int<N>`) with explicit `floor_div` (`Div`) vs.
//! `trunc_div` (`Quo`) semantics.
//!
//! **Intentional design invariant (`docs/NUMERIC_BOUNDS.md` B5):** `Int<N>` deliberately does
//! **NOT** implement `std::ops::Div`. Callers MUST choose [`Int::floor_div`] (Go `big.Int.Div`,
//! Euclidean division `0 <= r < |b|`) or [`Int::trunc_div`] (Go `big.Int.Quo`, truncating toward
//! zero) explicitly so Dynamic Plasma (`dp::next_resource_price`) and legacy PoW can never confuse
//! them.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use super::uint::{ParseIntError, Uint, U256};

/// Signed magnitude integer backed by [`Uint<N>`].
///
/// Canonical invariant: whenever `self.mag.is_zero()`, `self.neg` is `false`.
#[derive(Copy, Clone, Eq, PartialEq, Hash)]
pub struct Int<const N: usize> {
    pub neg: bool,
    pub mag: Uint<N>,
}

/// Canonical 256-bit signed magnitude integer.
pub type I256 = Int<4>;
/// Canonical 512-bit signed magnitude integer (`dp::next_resource_price`, `available_plasma`,
/// `add_chain_plasma`, `abi::pack` `U256(n)`).
pub type I512 = Int<8>;

impl<const N: usize> Default for Int<N> {
    #[inline]
    fn default() -> Self {
        Self::ZERO
    }
}

impl<const N: usize> Int<N> {
    /// Zero (`0`).
    pub const ZERO: Self = Self {
        neg: false,
        mag: Uint::ZERO,
    };

    /// Positive one (`+1`).
    pub const ONE: Self = Self {
        neg: false,
        mag: Uint::ONE,
    };

    /// Negative one (`-1`).
    pub const NEG_ONE: Self = Self {
        neg: true,
        mag: Uint::ONE,
    };

    /// Constructs a canonical [`Int`] enforcing `mag.is_zero() => !neg`.
    #[inline]
    #[must_use]
    pub const fn from_parts(neg: bool, mag: Uint<N>) -> Self {
        if mag.is_zero() {
            Self::ZERO
        } else {
            Self { neg, mag }
        }
    }

    /// Constructs a non-negative [`Int`] from a [`Uint<N>`].
    #[inline]
    #[must_use]
    pub const fn from_uint(mag: Uint<N>) -> Self {
        Self { neg: false, mag }
    }

    /// Constructs a non-positive [`Int`] from a [`Uint<N>`] (`-mag`).
    #[inline]
    #[must_use]
    pub const fn from_neg_uint(mag: Uint<N>) -> Self {
        Self::from_parts(true, mag)
    }

    /// Constructs an [`Int`] from a `u64`.
    #[inline]
    #[must_use]
    pub const fn from_u64(v: u64) -> Self {
        Self {
            neg: false,
            mag: Uint::from_u64(v),
        }
    }

    /// Constructs an [`Int`] from an `i64` (handles `i64::MIN` without overflow).
    #[inline]
    #[must_use]
    pub const fn from_i64(v: i64) -> Self {
        Self::from_parts(v < 0, Uint::from_u64(v.unsigned_abs()))
    }

    /// Constructs an [`Int`] from an `i128` (handles `i128::MIN` without overflow).
    #[inline]
    #[must_use]
    pub const fn from_i128(v: i128) -> Self {
        Self::from_parts(v < 0, Uint::from_u128(v.unsigned_abs()))
    }

    /// Returns `true` if `self == 0`.
    #[inline]
    #[must_use]
    pub const fn is_zero(&self) -> bool {
        self.mag.is_zero()
    }

    /// Returns `true` if `self < 0`.
    #[inline]
    #[must_use]
    pub const fn is_negative(&self) -> bool {
        self.neg && !self.mag.is_zero()
    }

    /// Returns `true` if `self > 0`.
    #[inline]
    #[must_use]
    pub const fn is_positive(&self) -> bool {
        !self.neg && !self.mag.is_zero()
    }

    /// Returns `-1` if `< 0`, `0` if `== 0`, or `+1` if `> 0` (matching Go `big.Int.Sign()`).
    #[inline]
    #[must_use]
    pub const fn signum(&self) -> i8 {
        if self.mag.is_zero() {
            0
        } else if self.neg {
            -1
        } else {
            1
        }
    }

    /// Returns `-self`.
    #[inline]
    #[must_use]
    pub const fn negate(self) -> Self {
        Self::from_parts(!self.neg, self.mag)
    }

    /// Returns the unsigned magnitude `|self|`.
    #[inline]
    #[must_use]
    pub const fn abs(self) -> Uint<N> {
        self.mag
    }

    /// Returns `|self| mod 2^64` (ignoring sign!), matching Go's `(*big.Int).Uint64()`.
    #[inline]
    #[must_use]
    pub const fn low_u64(self) -> u64 {
        self.mag.low_u64()
    }

    /// Returns the truncating signed 64-bit value matching Go's `(*big.Int).Int64()`.
    #[inline]
    #[must_use]
    pub const fn low_i64(self) -> i64 {
        let low = self.mag.low_u64();
        if self.is_negative() {
            low.wrapping_neg() as i64
        } else {
            low as i64
        }
    }

    /// Checked addition returning `None` if the magnitude overflows `Uint<N>`.
    #[inline]
    #[must_use]
    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        if self.neg == rhs.neg {
            let mag = self.mag.checked_add(rhs.mag)?;
            Some(Self::from_parts(self.neg, mag))
        } else {
            match self.mag.cmp(&rhs.mag) {
                Ordering::Equal => Some(Self::ZERO),
                Ordering::Greater => {
                    Some(Self::from_parts(self.neg, self.mag.wrapping_sub(rhs.mag)))
                }
                Ordering::Less => Some(Self::from_parts(rhs.neg, rhs.mag.wrapping_sub(self.mag))),
            }
        }
    }

    /// Checked subtraction returning `None` if the magnitude overflows `Uint<N>`.
    #[inline]
    #[must_use]
    pub fn checked_sub(self, rhs: Self) -> Option<Self> {
        self.checked_add(rhs.negate())
    }

    /// Checked multiplication returning `None` if the magnitude overflows `Uint<N>`.
    #[inline]
    #[must_use]
    pub fn checked_mul(self, rhs: Self) -> Option<Self> {
        let mag = self.mag.checked_mul(rhs.mag)?;
        Some(Self::from_parts(self.neg ^ rhs.neg, mag))
    }

    /// Truncated division toward zero, matching Go `(*big.Int).Quo(self, rhs)`.
    ///
    /// Returns `None` if `rhs == 0`.
    #[inline]
    #[must_use]
    pub fn trunc_div(self, rhs: Self) -> Option<Self> {
        if rhs.is_zero() {
            return None;
        }
        let (q_mag, _) = self.mag.div_rem(rhs.mag);
        Some(Self::from_parts(self.neg ^ rhs.neg, q_mag))
    }

    /// Euclidean division matching Go `(*big.Int).Div(self, rhs)` (`a = q * b + r` with
    /// `0 <= r < |b|`).
    ///
    /// - For `rhs > 0`: floors toward `-infinity` (exact `div_floor`, mandatory for
    ///   `dp::next_resource_price` when `used_plasma < target_plasma`).
    /// - For `rhs < 0`: rounds upward so remainder `r` remains strictly in `0..|rhs|`.
    /// - Returns `None` if `rhs == 0` or if `|q| + 1` overflows `Uint<N>`.
    #[inline]
    #[must_use]
    pub fn floor_div(self, rhs: Self) -> Option<Self> {
        self.euclidean_div_rem(rhs).map(|(q, _)| q)
    }

    /// Computes Euclidean `(quotient, remainder)` satisfying `self == q * rhs + r` with
    /// `0 <= r < |rhs|`, matching Go `(*big.Int).DivMod(self, rhs)`.
    #[inline]
    #[must_use]
    pub fn euclidean_div_rem(self, rhs: Self) -> Option<(Self, Uint<N>)> {
        if rhs.is_zero() {
            return None;
        }
        let (q_mag, r_mag) = self.mag.div_rem(rhs.mag);
        if self.is_negative() && !r_mag.is_zero() {
            let q_adj = q_mag.checked_add(Uint::ONE)?;
            let r_adj = rhs.mag.wrapping_sub(r_mag);
            // When self < 0 and r != 0:
            //   rhs > 0 => q = -(q_mag + 1)
            //   rhs < 0 => q = +(q_mag + 1)
            Some((Self::from_parts(!rhs.neg, q_adj), r_adj))
        } else {
            Some((Self::from_parts(self.neg ^ rhs.neg, q_mag), r_mag))
        }
    }

    /// Encodes `self mod 2^256` as a 32-byte big-endian two's-complement ABI word, matching Go
    /// `vm/abi/numbers.go::U256(n)` (`PaddedBigBytes(new(big.Int).And(n, BigP256m1), 32)`).
    ///
    /// This is the **sole** authorized mod-`2^256` wrap boundary in the codebase (`docs/NUMERIC_BOUNDS.md` B5).
    #[inline]
    #[must_use]
    pub const fn to_u256_twos_complement(self) -> [u8; 32] {
        const { assert!(N >= 4, "to_u256_twos_complement requires N >= 4") };
        let low: U256 = self.mag.truncate_low::<4>();
        if !self.neg || low.is_zero() {
            low.to_be_bytes_32()
        } else {
            U256::ZERO.wrapping_sub(low).to_be_bytes_32()
        }
    }

    /// Strictly parses a signed base-10 decimal integer string (optional leading `+` or `-`).
    pub fn from_dec_str(s: &str) -> Result<Self, ParseIntError> {
        let bytes = s.as_bytes();
        if bytes.is_empty() {
            return Err(ParseIntError::Empty);
        }
        let (neg, rest) = match bytes[0] {
            b'-' => (true, &s[1..]),
            b'+' => (false, &s[1..]),
            _ => (false, s),
        };
        if rest.is_empty() {
            return Err(ParseIntError::Empty);
        }
        let mag = Uint::<N>::from_dec_str(rest)?;
        Ok(Self::from_parts(neg, mag))
    }

    /// Formats `self` as a canonical base-10 signed decimal string (`"-0"` never emitted).
    #[must_use]
    pub fn to_dec_string(&self) -> String {
        if self.is_negative() {
            let mut s = String::with_capacity(1 + N * 20);
            s.push('-');
            s.push_str(&self.mag.to_dec_string());
            s
        } else {
            self.mag.to_dec_string()
        }
    }
}

impl<const N: usize> Ord for Int<N> {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.is_negative(), other.is_negative()) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => self.mag.cmp(&other.mag),
            (true, true) => other.mag.cmp(&self.mag),
        }
    }
}

impl<const N: usize> PartialOrd for Int<N> {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<const N: usize> From<i64> for Int<N> {
    #[inline]
    fn from(v: i64) -> Self {
        Self::from_i64(v)
    }
}

impl<const N: usize> From<u64> for Int<N> {
    #[inline]
    fn from(v: u64) -> Self {
        Self::from_u64(v)
    }
}

impl<const N: usize> From<Uint<N>> for Int<N> {
    #[inline]
    fn from(mag: Uint<N>) -> Self {
        Self::from_uint(mag)
    }
}

impl<const N: usize> FromStr for Int<N> {
    type Err = ParseIntError;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_dec_str(s)
    }
}

impl<const N: usize> fmt::Display for Int<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_dec_string())
    }
}

impl<const N: usize> fmt::Debug for Int<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_dec_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::uint::U512;
    use zenon_testkit::{check_prop, prop_assert, prop_assert_eq};

    #[test]
    fn floor_div_vs_trunc_div_matches_go() {
        // Negative dividend, positive divisor: Quo(-7, 3) == -2, Div(-7, 3) == -3.
        let neg7 = I512::from_i64(-7);
        let pos3 = I512::from_i64(3);
        assert_eq!(neg7.trunc_div(pos3), Some(I512::from_i64(-2)));
        assert_eq!(neg7.floor_div(pos3), Some(I512::from_i64(-3)));

        // Exact multiple: both equal -2.
        let neg6 = I512::from_i64(-6);
        assert_eq!(neg6.trunc_div(pos3), Some(I512::from_i64(-2)));
        assert_eq!(neg6.floor_div(pos3), Some(I512::from_i64(-2)));

        // Negative divisor: Go Div(-7, -3) == 3 (-7 = 3*(-3) + 2, 0 <= 2 < 3).
        let neg3 = I512::from_i64(-3);
        assert_eq!(neg7.floor_div(neg3), Some(I512::from_i64(3)));
        assert_eq!(I512::from_i64(7).floor_div(neg3), Some(I512::from_i64(-2)));

        // Division by zero returns None.
        assert_eq!(neg7.floor_div(I512::ZERO), None);
        assert_eq!(neg7.trunc_div(I512::ZERO), None);
    }

    #[test]
    fn low_u64_and_twos_complement_abi_pack() {
        // Go big.NewInt(-1).Uint64() == 1 (magnitude low 64 bits)
        assert_eq!(I512::from_i64(-1).low_u64(), 1);
        assert_eq!(I512::from_i64(-42).low_u64(), 42);
        assert_eq!(I512::from_i64(-1).low_i64(), -1);
        assert_eq!(I512::from_i64(-42).low_i64(), -42);

        // abi::pack U256(-1) == [0xff; 32]
        assert_eq!(I512::from_i64(-1).to_u256_twos_complement(), [0xff; 32]);
        assert_eq!(I512::ZERO.to_u256_twos_complement(), [0x00; 32]);

        // abi::pack U256(12 * (2^255 - 1)) == (6 * 2^256 - 12) mod 2^256 == 2^256 - 12
        let twelve_max = U512::from_u64(12)
            .checked_mul(U256::P255_M1.widen::<8>())
            .unwrap();
        let expected = U256::ZERO.wrapping_sub(U256::from_u64(12)).to_be_bytes_32();
        assert_eq!(
            I512::from_uint(twelve_max).to_u256_twos_complement(),
            expected
        );
    }

    #[test]
    fn int_cmp_negative_ordering() {
        // Two negative integers must order inversely by magnitude: -5 < -2, -100 < -1.
        assert!(I512::from_i64(-5) < I512::from_i64(-2));
        assert!(I512::from_i64(-2) > I512::from_i64(-5));
        assert!(I512::from_i64(-100) < I512::from_i64(-1));
        assert!(I512::from_i64(-1) > I512::from_i64(-100));
        assert_eq!(I512::from_i64(-5).cmp(&I512::from_i64(-5)), Ordering::Equal);

        // Multi-limb negatives with same high limb and different low limb:
        // -(2^128 + 10) < -(2^128 + 3)
        let neg_big_lo = I512::from_neg_uint(U512::from_limbs([10, 0, 1, 0, 0, 0, 0, 0]));
        let neg_small_lo = I512::from_neg_uint(U512::from_limbs([3, 0, 1, 0, 0, 0, 0, 0]));
        assert!(neg_big_lo < neg_small_lo);
        assert!(neg_small_lo > neg_big_lo);

        // Multi-limb negatives with different high limb: -(2*2^128 + 1) < -(1*2^128 + u64::MAX)
        let neg_hi2 = I512::from_neg_uint(U512::from_limbs([1, 0, 2, 0, 0, 0, 0, 0]));
        let neg_hi1 = I512::from_neg_uint(U512::from_limbs([u64::MAX, 0, 1, 0, 0, 0, 0, 0]));
        assert!(neg_hi2 < neg_hi1);
        assert!(neg_hi1 > neg_hi2);

        // Cross-sign & positive ordering sanity checks
        assert!(I512::from_i64(-1) < I512::ZERO);
        assert!(I512::ZERO < I512::ONE);
        assert!(I512::from_i64(2) < I512::from_i64(5));
    }

    #[test]
    fn dp_129_bit_signed_numerator_floor_div() {
        // Worst-case negative DP delta: used = 0, target = u64::MAX, cur = u64::MAX.
        // num = (0 - u64::MAX) * u64::MAX = -(2^64 - 1)^2 (129-bit signed!).
        let used = I512::ZERO;
        let target = I512::from_u64(u64::MAX);
        let cur = I512::from_u64(u64::MAX);
        let num = used.checked_sub(target).unwrap().checked_mul(cur).unwrap();
        let q1 = num.floor_div(target).unwrap();
        assert_eq!(q1, I512::from_neg_uint(U512::from_u64(u64::MAX)));
        let change = q1.floor_div(I512::from_u64(8)).unwrap();
        // -(2^64 - 1) / 8 floored toward -inf = -2^61
        assert_eq!(change, I512::from_neg_uint(U512::from_u64(1u64 << 61)));
    }

    #[test]
    fn prop_euclidean_floor_div_and_trunc_div_laws() {
        check_prop("prop_int_floor_vs_trunc_div", |g| {
            let a = I512::from_i128(i128::from(g.boundary_i64()) * i128::from(g.boundary_i64()));
            let b_raw = g.boundary_i64();
            if b_raw == 0 {
                return Ok(());
            }
            let b = I512::from_i64(b_raw);
            let (q_euc, r_euc) = a.euclidean_div_rem(b).unwrap();
            let q_trunc = a.trunc_div(b).unwrap();

            // 0 <= r_euc < |b| and a == q_euc * b + r_euc
            prop_assert!(r_euc < b.abs());
            let recon = q_euc
                .checked_mul(b)
                .unwrap()
                .checked_add(I512::from_uint(r_euc))
                .unwrap();
            prop_assert_eq!(recon, a);

            // Strict divergence rule when b > 0:
            if b.is_positive() {
                if a.is_negative() && !r_euc.is_zero() {
                    prop_assert_eq!(q_euc, q_trunc.checked_sub(I512::ONE).unwrap());
                } else {
                    prop_assert_eq!(q_euc, q_trunc);
                }
            }

            // Decimal roundtrip
            prop_assert_eq!(I512::from_dec_str(&a.to_dec_string()), Ok(a));
            Ok(())
        });
    }
}
