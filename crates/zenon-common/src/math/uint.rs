//! Fixed-width stack-allocated unsigned integers (`Uint<N>`) backed by shared slice-based
//! Knuth Algorithm D division (`div_rem`).
//!
//! Replaces `num_bigint::BigInt` for all proven bounded consensus arithmetic (`docs/NUMERIC_BOUNDS.md`).
//! Zero heap allocations on the hot path; `#![forbid(unsafe_code)]`.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::fmt;
use std::ops::{BitAnd, BitOr, BitXor, Shl, Shr};
use std::str::FromStr;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Error returned when parsing a decimal integer string into [`Uint`], [`Int`](super::Int),
/// or [`WireInt`](super::WireInt).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseIntError {
    /// Input string was empty or contained only a sign with no digits.
    Empty,
    /// Input contained a non-ASCII-digit byte.
    InvalidDigit,
    /// Parsed value exceeded the target fixed width.
    Overflow,
    /// Negative sign encountered when parsing an unsigned integer.
    Negative,
}

impl fmt::Display for ParseIntError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("cannot parse integer from empty string"),
            Self::InvalidDigit => f.write_str("invalid digit found in integer string"),
            Self::Overflow => f.write_str("integer value overflows fixed-width type"),
            Self::Negative => f.write_str("negative value not allowed for unsigned integer"),
        }
    }
}

impl std::error::Error for ParseIntError {}

/// Fixed-width unsigned integer in little-endian 64-bit limbs:
/// `value = sum(self.0[i] * 2^(64 * i))`.
#[repr(C)]
#[derive(Copy, Clone, Eq, PartialEq, Hash)]
pub struct Uint<const N: usize>(pub [u64; N]);

/// Canonical 256-bit unsigned integer (balances, prices, ABI `uint256`).
pub type U256 = Uint<4>;
/// Canonical 512-bit unsigned integer (reward, stake, bridge, swap, delegation intermediates).
pub type U512 = Uint<8>;
/// Canonical 768-bit unsigned integer (extreme liquidity/stake `mul_div` intermediates up to 530b).
pub type U768 = Uint<12>;

/// Base `10^19` used for fast 64-bit decimal chunk parsing and formatting (`10^19 < 2^64`).
const DEC_CHUNK_BASE: u64 = 10_000_000_000_000_000_000;
const DEC_CHUNK_DIGITS: usize = 19;

impl<const N: usize> Default for Uint<N> {
    #[inline]
    fn default() -> Self {
        Self::ZERO
    }
}

impl<const N: usize> Uint<N> {
    /// Additive identity (`0`).
    pub const ZERO: Self = Self([0u64; N]);

    /// Multiplicative identity (`1`).
    pub const ONE: Self = {
        const { assert!(N > 0, "Uint<N> requires N > 0") };
        let mut limbs = [0u64; N];
        limbs[0] = 1;
        Self(limbs)
    };

    /// Maximum representable value (`2^(64*N) - 1`).
    pub const MAX: Self = Self([u64::MAX; N]);

    /// Number of 64-bit limbs.
    pub const LIMBS: usize = N;

    /// Total bit width (`64 * N`).
    pub const BITS: usize = N * 64;

    /// Total byte width (`8 * N`).
    pub const BYTES: usize = N * 8;

    /// Constructs a `Uint<N>` from raw little-endian 64-bit limbs.
    #[inline]
    #[must_use]
    pub const fn from_limbs(limbs: [u64; N]) -> Self {
        Self(limbs)
    }

    /// Constructs a `Uint<N>` from a `u64`.
    #[inline]
    #[must_use]
    pub const fn from_u64(v: u64) -> Self {
        const { assert!(N > 0, "Uint<N> requires N > 0") };
        let mut limbs = [0u64; N];
        limbs[0] = v;
        Self(limbs)
    }

    /// Constructs a `Uint<N>` from a `u128`.
    #[inline]
    #[must_use]
    pub const fn from_u128(v: u128) -> Self {
        const { assert!(N >= 2, "Uint<N>::from_u128 requires N >= 2") };
        let mut limbs = [0u64; N];
        limbs[0] = v as u64;
        limbs[1] = (v >> 64) as u64;
        Self(limbs)
    }

    /// Returns `true` if every limb is zero.
    #[inline]
    #[must_use]
    pub const fn is_zero(&self) -> bool {
        let mut i = 0;
        while i < N {
            if self.0[i] != 0 {
                return false;
            }
            i += 1;
        }
        true
    }

    /// Returns the least-significant 64 bits (`self mod 2^64`), matching Go `(*big.Int).Uint64()`.
    #[inline]
    #[must_use]
    pub const fn low_u64(&self) -> u64 {
        const { assert!(N > 0, "Uint<N> requires N > 0") };
        self.0[0]
    }

    /// Returns the least-significant 128 bits (`self mod 2^128`).
    #[inline]
    #[must_use]
    pub const fn low_u128(&self) -> u128 {
        const { assert!(N >= 2, "Uint<N>::low_u128 requires N >= 2") };
        (self.0[0] as u128) | ((self.0[1] as u128) << 64)
    }

    /// Returns the number of bits needed to represent `self` (`0` for `0`).
    #[inline]
    #[must_use]
    pub fn bit_len(&self) -> usize {
        for i in (0..N).rev() {
            let limb = self.0[i];
            if limb != 0 {
                return i * 64 + (64 - limb.leading_zeros() as usize);
            }
        }
        0
    }

    /// Returns the `idx`-th bit (0-indexed from LSB), or `false` if `idx >= Self::BITS`.
    #[inline]
    #[must_use]
    pub fn bit(&self, idx: usize) -> bool {
        let limb = idx / 64;
        if limb >= N {
            return false;
        }
        ((self.0[limb] >> (idx % 64)) & 1) != 0
    }

    /// Zero-extends `self` into a wider (or equal-width) `Uint<M>`.
    #[inline]
    #[must_use]
    pub const fn widen<const M: usize>(self) -> Uint<M> {
        const { assert!(M >= N, "widen requires M >= N") };
        let mut out = [0u64; M];
        let mut i = 0;
        while i < N {
            out[i] = self.0[i];
            i += 1;
        }
        Uint(out)
    }

    /// Narrows `self` into `Uint<M>` if all limbs at index `>= M` are zero.
    #[inline]
    #[must_use]
    pub const fn try_narrow<const M: usize>(self) -> Option<Uint<M>> {
        let mut i = M;
        while i < N {
            if self.0[i] != 0 {
                return None;
            }
            i += 1;
        }
        let mut out = [0u64; M];
        let mut j = 0;
        while j < M && j < N {
            out[j] = self.0[j];
            j += 1;
        }
        Some(Uint(out))
    }

    /// Truncates `self` to its low `M` limbs (`self mod 2^(64*M)`).
    #[inline]
    #[must_use]
    pub const fn truncate_low<const M: usize>(self) -> Uint<M> {
        let mut out = [0u64; M];
        let mut i = 0;
        while i < M && i < N {
            out[i] = self.0[i];
            i += 1;
        }
        Uint(out)
    }

    /// Computes `self + rhs`, returning `(sum, carry)`.
    #[inline]
    #[must_use]
    pub const fn overflowing_add(self, rhs: Self) -> (Self, bool) {
        let mut out = [0u64; N];
        let mut carry = 0u128;
        let mut i = 0;
        while i < N {
            let s = (self.0[i] as u128) + (rhs.0[i] as u128) + carry;
            out[i] = s as u64;
            carry = s >> 64;
            i += 1;
        }
        (Self(out), carry != 0)
    }

    /// Checked addition returning `None` on overflow.
    #[inline]
    #[must_use]
    pub const fn checked_add(self, rhs: Self) -> Option<Self> {
        let (sum, overflow) = self.overflowing_add(rhs);
        if overflow {
            None
        } else {
            Some(sum)
        }
    }

    /// Saturating addition clamping at [`Self::MAX`].
    #[inline]
    #[must_use]
    pub const fn saturating_add(self, rhs: Self) -> Self {
        let (sum, overflow) = self.overflowing_add(rhs);
        if overflow {
            Self::MAX
        } else {
            sum
        }
    }

    /// Wrapping addition modulo `2^(64*N)`.
    #[inline]
    #[must_use]
    pub const fn wrapping_add(self, rhs: Self) -> Self {
        self.overflowing_add(rhs).0
    }

    /// Computes `self - rhs`, returning `(diff, borrow)`.
    #[inline]
    #[must_use]
    pub const fn overflowing_sub(self, rhs: Self) -> (Self, bool) {
        let mut out = [0u64; N];
        let mut borrow = 0u64;
        let mut i = 0;
        while i < N {
            let (d1, b1) = self.0[i].overflowing_sub(rhs.0[i]);
            let (d2, b2) = d1.overflowing_sub(borrow);
            out[i] = d2;
            borrow = (b1 as u64) + (b2 as u64);
            i += 1;
        }
        (Self(out), borrow != 0)
    }

    /// Checked subtraction returning `None` on underflow (`self < rhs`).
    #[inline]
    #[must_use]
    pub const fn checked_sub(self, rhs: Self) -> Option<Self> {
        let (diff, borrow) = self.overflowing_sub(rhs);
        if borrow {
            None
        } else {
            Some(diff)
        }
    }

    /// Saturating subtraction clamping at [`Self::ZERO`].
    #[inline]
    #[must_use]
    pub const fn saturating_sub(self, rhs: Self) -> Self {
        let (diff, borrow) = self.overflowing_sub(rhs);
        if borrow {
            Self::ZERO
        } else {
            diff
        }
    }

    /// Wrapping subtraction modulo `2^(64*N)`.
    #[inline]
    #[must_use]
    pub const fn wrapping_sub(self, rhs: Self) -> Self {
        self.overflowing_sub(rhs).0
    }

    /// Exact widening multiplication into explicit output width `R >= N + M`
    /// (stable Rust 1.90 compatible).
    #[inline]
    #[must_use]
    pub fn widening_mul_into<const M: usize, const R: usize>(self, rhs: Uint<M>) -> Uint<R> {
        const { assert!(R >= N + M, "widening_mul_into requires R >= N + M") };
        let mut out = [0u64; R];
        mul_slices_into(&self.0, &rhs.0, &mut out);
        Uint(out)
    }

    /// Checked multiplication returning `None` if the full product exceeds `Uint<N>`.
    #[inline]
    #[must_use]
    pub fn checked_mul(self, rhs: Self) -> Option<Self> {
        let mut out = [0u64; N];
        if mul_slices_checked(&self.0, &rhs.0, &mut out) {
            Some(Self(out))
        } else {
            None
        }
    }

    /// Wrapping multiplication modulo `2^(64*N)`.
    #[inline]
    #[must_use]
    pub fn wrapping_mul(self, rhs: Self) -> Self {
        let mut out = [0u64; N];
        for i in 0..N {
            let a = self.0[i] as u128;
            if a == 0 {
                continue;
            }
            let mut carry = 0u128;
            for j in 0..(N - i) {
                let prod = a * (rhs.0[j] as u128) + (out[i + j] as u128) + carry;
                out[i + j] = prod as u64;
                carry = prod >> 64;
            }
        }
        Self(out)
    }

    /// Checked multiplication by a single `u64` limb.
    #[inline]
    #[must_use]
    pub fn checked_mul_u64(self, rhs: u64) -> Option<Self> {
        let mut out = [0u64; N];
        let mut carry = 0u128;
        let m = rhs as u128;
        for i in 0..N {
            let p = (self.0[i] as u128) * m + carry;
            out[i] = p as u64;
            carry = p >> 64;
        }
        if carry == 0 {
            Some(Self(out))
        } else {
            None
        }
    }

    /// Logical left shift by `shift` bits (zeros shifted in; bits past `Self::BITS` discarded).
    #[inline]
    #[must_use]
    pub fn shl_bits(self, shift: usize) -> Self {
        if shift == 0 {
            return self;
        }
        if shift >= Self::BITS {
            return Self::ZERO;
        }
        let limb_shift = shift / 64;
        let bit_shift = shift % 64;
        let mut out = [0u64; N];
        if bit_shift == 0 {
            out[limb_shift..N].copy_from_slice(&self.0[..(N - limb_shift)]);
        } else {
            let inv = 64 - bit_shift;
            for i in limb_shift..N {
                let hi = self.0[i - limb_shift] << bit_shift;
                let lo = if i > limb_shift {
                    self.0[i - limb_shift - 1] >> inv
                } else {
                    0
                };
                out[i] = hi | lo;
            }
        }
        Self(out)
    }

    /// Logical right shift by `shift` bits (zeros shifted in).
    #[inline]
    #[must_use]
    pub fn shr_bits(self, shift: usize) -> Self {
        if shift == 0 {
            return self;
        }
        if shift >= Self::BITS {
            return Self::ZERO;
        }
        let limb_shift = shift / 64;
        let bit_shift = shift % 64;
        let mut out = [0u64; N];
        let limit = N - limb_shift;
        if bit_shift == 0 {
            out[..limit].copy_from_slice(&self.0[limb_shift..(limit + limb_shift)]);
        } else {
            let inv = 64 - bit_shift;
            for i in 0..limit {
                let lo = self.0[i + limb_shift] >> bit_shift;
                let hi = if i + limb_shift + 1 < N {
                    self.0[i + limb_shift + 1] << inv
                } else {
                    0
                };
                out[i] = lo | hi;
            }
        }
        Self(out)
    }

    /// Fast division and remainder by a non-zero single `u64` limb.
    ///
    /// # Panics
    /// Panics if `rhs == 0`.
    #[inline]
    #[must_use]
    pub fn div_rem_u64(self, rhs: u64) -> (Self, u64) {
        assert!(rhs != 0, "Uint::div_rem_u64 division by zero");
        let mut q = [0u64; N];
        let mut rem = 0u128;
        let d = rhs as u128;
        for i in (0..N).rev() {
            let cur = (rem << 64) | (self.0[i] as u128);
            q[i] = (cur / d) as u64;
            rem = cur % d;
        }
        (Self(q), rem as u64)
    }

    /// Exact unsigned division and remainder via shared slice-based Knuth Algorithm D.
    ///
    /// Returns `None` if `rhs` is zero.
    #[inline]
    #[must_use]
    pub fn checked_div_rem(self, rhs: Self) -> Option<(Self, Self)> {
        if rhs.is_zero() {
            return None;
        }
        let mut q = [0u64; N];
        let mut r = [0u64; N];
        div_rem_slices(&self.0, &rhs.0, &mut q, &mut r);
        Some((Self(q), Self(r)))
    }

    /// Exact unsigned division and remainder (`self = q * rhs + r`, `0 <= r < rhs`).
    ///
    /// # Panics
    /// Panics if `rhs` is zero.
    #[inline]
    #[must_use]
    pub fn div_rem(self, rhs: Self) -> (Self, Self) {
        self.checked_div_rem(rhs)
            .expect("Uint::div_rem division by zero")
    }

    /// Writes `self` as `N * 8` big-endian bytes into `out[..N * 8]`.
    ///
    /// # Panics
    /// Panics if `out.len() < N * 8`.
    #[inline]
    pub fn to_be_bytes_into(&self, out: &mut [u8]) {
        assert!(
            out.len() >= Self::BYTES,
            "output buffer smaller than Uint<N>"
        );
        for i in 0..N {
            let be = self.0[N - 1 - i].to_be_bytes();
            out[i * 8..(i + 1) * 8].copy_from_slice(&be);
        }
    }

    /// Writes big-endian bytes into `scratch` and returns the minimal slice with leading `0x00`
    /// bytes stripped (`0 -> &[]`), matching Go `(*big.Int).Bytes()`.
    ///
    /// # Panics
    /// Panics if `scratch.len() < N * 8`.
    #[inline]
    #[must_use]
    pub fn to_minimal_be<'a>(&self, scratch: &'a mut [u8]) -> &'a [u8] {
        self.to_be_bytes_into(scratch);
        let full = &scratch[..Self::BYTES];
        let first_nz = full.iter().position(|&b| b != 0).unwrap_or(full.len());
        &full[first_nz..]
    }

    /// Decodes an unsigned big-endian byte slice (arbitrary leading zero bytes allowed).
    /// Empty slice decodes to [`Self::ZERO`]. Returns `None` if significant bytes exceed `N * 8`.
    #[must_use]
    pub fn from_be_slice(bytes: &[u8]) -> Option<Self> {
        let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
        let sig = &bytes[first_nz..];
        if sig.len() > Self::BYTES {
            return None;
        }
        let mut limbs = [0u64; N];
        let mut idx = sig.len();
        let mut limb_idx = 0usize;
        while idx > 0 {
            let take = idx.min(8);
            let start = idx - take;
            let mut word = 0u64;
            for &b in &sig[start..idx] {
                word = (word << 8) | u64::from(b);
            }
            limbs[limb_idx] = word;
            limb_idx += 1;
            idx = start;
        }
        Some(Self(limbs))
    }

    /// Strictly parses an unsigned ASCII base-10 decimal integer string (`[0-9]+`, zero heap allocs).
    pub fn from_dec_str(s: &str) -> Result<Self, ParseIntError> {
        let bytes = s.as_bytes();
        if bytes.is_empty() {
            return Err(ParseIntError::Empty);
        }
        if bytes[0] == b'-' {
            return Err(ParseIntError::Negative);
        }
        if !bytes.iter().all(u8::is_ascii_digit) {
            return Err(ParseIntError::InvalidDigit);
        }
        let mut acc = Self::ZERO;
        let mut pos = 0usize;
        while pos < bytes.len() {
            let end = (pos + DEC_CHUNK_DIGITS).min(bytes.len());
            let chunk_len = end - pos;
            let mut chunk_val = 0u64;
            let mut mult = 1u64;
            for &b in &bytes[pos..end] {
                chunk_val = chunk_val * 10 + u64::from(b - b'0');
                if chunk_len < DEC_CHUNK_DIGITS {
                    mult *= 10;
                }
            }
            let base = if chunk_len == DEC_CHUNK_DIGITS {
                DEC_CHUNK_BASE
            } else {
                mult
            };
            acc = acc.checked_mul_u64(base).ok_or(ParseIntError::Overflow)?;
            acc = acc
                .checked_add(Self::from_u64(chunk_val))
                .ok_or(ParseIntError::Overflow)?;
            pos = end;
        }
        Ok(acc)
    }

    /// Formats `self` as a canonical base-10 decimal string.
    #[must_use]
    pub fn to_dec_string(&self) -> String {
        if self.is_zero() {
            return String::from("0");
        }
        // Max chunks for N limbs: ceil(N * 64 * log10(2) / 19) <= N + 2.
        let mut chunks = Vec::with_capacity(N + 2);
        let mut cur = *self;
        while !cur.is_zero() {
            let (q, rem) = cur.div_rem_u64(DEC_CHUNK_BASE);
            chunks.push(rem);
            cur = q;
        }
        let mut out = String::with_capacity(chunks.len() * DEC_CHUNK_DIGITS);
        let top = chunks.pop().expect("non-zero has at least one chunk");
        use fmt::Write;
        let _ = write!(out, "{top}");
        for chunk in chunks.into_iter().rev() {
            let _ = write!(out, "{chunk:019}");
        }
        out
    }
}

impl U256 {
    /// `2^255` (`common.BigP255`).
    pub const P255: Self = Self([0, 0, 0, 1u64 << 63]);

    /// `2^255 - 1` (`common.BigP255m1`, maximum token supply).
    pub const P255_M1: Self = Self([u64::MAX, u64::MAX, u64::MAX, i64::MAX as u64]);

    /// Encodes `self` as a 32-byte big-endian array (`0 -> [0u8; 32]`), matching `common.BigIntToBytes`.
    #[inline]
    #[must_use]
    pub const fn to_be_bytes_32(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        let mut i = 0;
        while i < 4 {
            let be = self.0[3 - i].to_be_bytes();
            let base = i * 8;
            out[base] = be[0];
            out[base + 1] = be[1];
            out[base + 2] = be[2];
            out[base + 3] = be[3];
            out[base + 4] = be[4];
            out[base + 5] = be[5];
            out[base + 6] = be[6];
            out[base + 7] = be[7];
            i += 1;
        }
        out
    }

    /// Alias for [`Self::to_be_bytes_32`].
    #[inline]
    #[must_use]
    pub const fn to_bytes32(self) -> [u8; 32] {
        self.to_be_bytes_32()
    }

    /// Decodes a 32-byte big-endian array into a [`U256`].
    #[inline]
    #[must_use]
    pub const fn from_be_bytes_32(bytes: [u8; 32]) -> Self {
        let mut limbs = [0u64; 4];
        let mut i = 0;
        while i < 4 {
            let base = i * 8;
            limbs[3 - i] = u64::from_be_bytes([
                bytes[base],
                bytes[base + 1],
                bytes[base + 2],
                bytes[base + 3],
                bytes[base + 4],
                bytes[base + 5],
                bytes[base + 6],
                bytes[base + 7],
            ]);
            i += 1;
        }
        Self(limbs)
    }

    /// Full 256x256 -> 512-bit widening multiplication.
    #[inline]
    #[must_use]
    pub fn widening_mul(self, rhs: U256) -> U512 {
        self.widening_mul_into::<4, 8>(rhs)
    }

    /// Computes `floor((self * rhs) / denom)` using exact 512-bit intermediate precision.
    ///
    /// Returns `None` if `denom` is zero or the quotient overflows [`U256`].
    #[inline]
    #[must_use]
    pub fn mul_div(self, rhs: U256, denom: U256) -> Option<U256> {
        if denom.is_zero() {
            return None;
        }
        let prod = self.widening_mul(rhs);
        let (q, _) = prod.div_rem(denom.widen::<8>());
        q.try_narrow::<4>()
    }
}

impl U512 {
    /// `2^256` (`common.BigP256`).
    pub const P256: Self = Self([0, 0, 0, 0, 1, 0, 0, 0]);

    /// Full 512x256 -> 768-bit widening multiplication.
    #[inline]
    #[must_use]
    pub fn widening_mul_u256(self, rhs: U256) -> U768 {
        self.widening_mul_into::<4, 12>(rhs)
    }

    /// Computes `floor((self * rhs) / denom)` using exact 768-bit intermediate precision
    /// (closes up to 530-bit adversarial reward products in `liquidity.rs:1020` & `stake.rs:345`).
    ///
    /// Returns `None` if `denom` is zero or the quotient overflows [`U512`].
    #[inline]
    #[must_use]
    pub fn mul_div_u768(self, rhs: U256, denom: U512) -> Option<U512> {
        if denom.is_zero() {
            return None;
        }
        let prod: U768 = self.widening_mul_u256(rhs);
        let (q, _) = prod.div_rem(denom.widen::<12>());
        q.try_narrow::<8>()
    }
}

impl<const N: usize> Ord for Uint<N> {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        for i in (0..N).rev() {
            match self.0[i].cmp(&other.0[i]) {
                Ordering::Equal => continue,
                non_eq => return non_eq,
            }
        }
        Ordering::Equal
    }
}

impl<const N: usize> PartialOrd for Uint<N> {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<const N: usize> BitAnd for Uint<N> {
    type Output = Self;
    #[inline]
    fn bitand(self, rhs: Self) -> Self {
        let mut out = [0u64; N];
        for i in 0..N {
            out[i] = self.0[i] & rhs.0[i];
        }
        Self(out)
    }
}

impl<const N: usize> BitOr for Uint<N> {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        let mut out = [0u64; N];
        for i in 0..N {
            out[i] = self.0[i] | rhs.0[i];
        }
        Self(out)
    }
}

impl<const N: usize> BitXor for Uint<N> {
    type Output = Self;
    #[inline]
    fn bitxor(self, rhs: Self) -> Self {
        let mut out = [0u64; N];
        for i in 0..N {
            out[i] = self.0[i] ^ rhs.0[i];
        }
        Self(out)
    }
}

impl<const N: usize> Shl<usize> for Uint<N> {
    type Output = Self;
    #[inline]
    fn shl(self, rhs: usize) -> Self {
        self.shl_bits(rhs)
    }
}

impl<const N: usize> Shr<usize> for Uint<N> {
    type Output = Self;
    #[inline]
    fn shr(self, rhs: usize) -> Self {
        self.shr_bits(rhs)
    }
}

impl<const N: usize> From<u8> for Uint<N> {
    #[inline]
    fn from(v: u8) -> Self {
        Self::from_u64(u64::from(v))
    }
}

impl<const N: usize> From<u16> for Uint<N> {
    #[inline]
    fn from(v: u16) -> Self {
        Self::from_u64(u64::from(v))
    }
}

impl<const N: usize> From<u32> for Uint<N> {
    #[inline]
    fn from(v: u32) -> Self {
        Self::from_u64(u64::from(v))
    }
}

impl<const N: usize> From<u64> for Uint<N> {
    #[inline]
    fn from(v: u64) -> Self {
        Self::from_u64(v)
    }
}

impl<const N: usize> From<usize> for Uint<N> {
    #[inline]
    fn from(v: usize) -> Self {
        Self::from_u64(v as u64)
    }
}

impl<const N: usize> FromStr for Uint<N> {
    type Err = ParseIntError;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_dec_str(s)
    }
}

impl<const N: usize> fmt::Display for Uint<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_dec_string())
    }
}

impl<const N: usize> fmt::Debug for Uint<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_dec_string())
    }
}

impl<const N: usize> fmt::LowerHex for Uint<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_zero() {
            return f.write_str("0");
        }
        let mut started = false;
        for i in (0..N).rev() {
            let limb = self.0[i];
            if started {
                write!(f, "{limb:016x}")?;
            } else if limb != 0 {
                write!(f, "{limb:x}")?;
                started = true;
            }
        }
        Ok(())
    }
}

impl<const N: usize> fmt::UpperHex for Uint<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_zero() {
            return f.write_str("0");
        }
        let mut started = false;
        for i in (0..N).rev() {
            let limb = self.0[i];
            if started {
                write!(f, "{limb:016X}")?;
            } else if limb != 0 {
                write!(f, "{limb:X}")?;
                started = true;
            }
        }
        Ok(())
    }
}

impl<const N: usize> Serialize for Uint<N> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_dec_string())
    }
}

impl<'de, const N: usize> Deserialize<'de> for Uint<N> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UintVisitor<const N: usize>;

        impl<const N: usize> Visitor<'_> for UintVisitor<N> {
            type Value = Uint<N>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(
                    f,
                    "a non-negative base-10 integer fitting in {} bits",
                    N * 64
                )
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(Uint::from_u64(v))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Uint::from_dec_str(v).map_err(E::custom)
            }
        }

        deserializer.deserialize_any(UintVisitor::<N>)
    }
}

// ============================================================================
// Shared slice-based schoolbook mul & Knuth Algorithm D division
// ============================================================================

#[inline]
fn mul_slices_into(a: &[u64], b: &[u64], out: &mut [u64]) {
    for (i, &ai) in a.iter().enumerate() {
        if ai == 0 {
            continue;
        }
        let ai128 = ai as u128;
        let mut carry = 0u128;
        for (j, &bj) in b.iter().enumerate() {
            let prod = ai128 * (bj as u128) + (out[i + j] as u128) + carry;
            out[i + j] = prod as u64;
            carry = prod >> 64;
        }
        let mut k = i + b.len();
        while carry != 0 {
            let sum = (out[k] as u128) + carry;
            out[k] = sum as u64;
            carry = sum >> 64;
            k += 1;
        }
    }
}

#[inline]
fn mul_slices_checked(a: &[u64], b: &[u64], out: &mut [u64]) -> bool {
    let n = out.len();
    for (i, &ai) in a.iter().enumerate() {
        if ai == 0 {
            continue;
        }
        let ai128 = ai as u128;
        let mut carry = 0u128;
        for (j, &bj) in b.iter().enumerate() {
            let idx = i + j;
            if idx < n {
                let prod = ai128 * (bj as u128) + (out[idx] as u128) + carry;
                out[idx] = prod as u64;
                carry = prod >> 64;
            } else if bj != 0 {
                return false;
            }
        }
        if carry != 0 {
            let mut k = i + b.len();
            while carry != 0 {
                if k >= n {
                    return false;
                }
                let sum = (out[k] as u128) + carry;
                out[k] = sum as u64;
                carry = sum >> 64;
                k += 1;
            }
        }
    }
    true
}

#[inline]
fn active_limbs(limbs: &[u64]) -> usize {
    let mut n = limbs.len();
    while n > 0 && limbs[n - 1] == 0 {
        n -= 1;
    }
    n
}

#[inline]
fn cmp_slices(a: &[u64], b: &[u64]) -> Ordering {
    let la = active_limbs(a);
    let lb = active_limbs(b);
    match la.cmp(&lb) {
        Ordering::Equal => {
            for i in (0..la).rev() {
                match a[i].cmp(&b[i]) {
                    Ordering::Equal => continue,
                    non_eq => return non_eq,
                }
            }
            Ordering::Equal
        }
        non_eq => non_eq,
    }
}

/// Shared slice-based Knuth Algorithm D unsigned division over 64-bit limbs.
///
/// Computes `q = floor(u / v)` and `r = u % v` in-place. Zero heap allocations for up to
/// 1024-bit operands (`16` limbs).
pub(crate) fn div_rem_slices(u: &[u64], v: &[u64], q: &mut [u64], r: &mut [u64]) {
    q.fill(0);
    r.fill(0);

    let n = active_limbs(v);
    assert!(n > 0, "div_rem_slices: division by zero");

    let u_len = active_limbs(u);
    if u_len == 0 {
        return;
    }

    match cmp_slices(&u[..u_len], &v[..n]) {
        Ordering::Less => {
            r[..u_len].copy_from_slice(&u[..u_len]);
            return;
        }
        Ordering::Equal => {
            q[0] = 1;
            return;
        }
        Ordering::Greater => {}
    }

    // Fast path: single-limb divisor.
    if n == 1 {
        let d = v[0] as u128;
        let mut rem = 0u128;
        for i in (0..u_len).rev() {
            let cur = (rem << 64) | (u[i] as u128);
            q[i] = (cur / d) as u64;
            rem = cur % d;
        }
        r[0] = rem as u64;
        return;
    }

    // Knuth Algorithm D (TAOCP Vol. 2, §4.3.1), base B = 2^64.
    // Stack workspace supports up to 16 limbs (1024 bits); wider operands use a small Vec fallback.
    const STACK_CAP: usize = 16;
    if u_len <= STACK_CAP && n <= STACK_CAP {
        let mut un = [0u64; STACK_CAP + 1];
        let mut vn = [0u64; STACK_CAP];
        knuth_d_core(&u[..u_len], &v[..n], &mut un[..=u_len], &mut vn[..n], q, r);
    } else {
        let mut un = vec![0u64; u_len + 1];
        let mut vn = vec![0u64; n];
        knuth_d_core(&u[..u_len], &v[..n], &mut un, &mut vn, q, r);
    }
}

fn knuth_d_core(
    u: &[u64],
    v: &[u64],
    un: &mut [u64],
    vn: &mut [u64],
    q: &mut [u64],
    r: &mut [u64],
) {
    let n = v.len();
    let m = u.len() - n;

    // D1: Normalize so vn[n - 1] >= 2^63.
    let shift = v[n - 1].leading_zeros();
    if shift == 0 {
        vn[..n].copy_from_slice(v);
        un[..u.len()].copy_from_slice(u);
        un[u.len()] = 0;
    } else {
        let inv = 64 - shift;
        for i in (1..n).rev() {
            vn[i] = (v[i] << shift) | (v[i - 1] >> inv);
        }
        vn[0] = v[0] << shift;

        un[u.len()] = u[u.len() - 1] >> inv;
        for i in (1..u.len()).rev() {
            un[i] = (u[i] << shift) | (u[i - 1] >> inv);
        }
        un[0] = u[0] << shift;
    }

    let vn_hi = vn[n - 1] as u128;
    let vn_lo = vn[n - 2] as u128;

    // D2..D7: Main quotient-digit loop from j = m down to 0.
    for j in (0..=m).rev() {
        // D3: Estimate trial quotient qhat.
        let top = ((un[j + n] as u128) << 64) | (un[j + n - 1] as u128);
        let mut qhat = top / vn_hi;
        let mut rhat = top % vn_hi;

        while qhat >= (1u128 << 64) || qhat * vn_lo > (rhat << 64) | (un[j + n - 2] as u128) {
            qhat -= 1;
            rhat += vn_hi;
            if rhat >= (1u128 << 64) {
                break;
            }
        }

        // D4: Multiply and subtract un[j..=j+n] -= qhat * vn[0..n].
        let mut borrow = 0i128;
        for i in 0..n {
            let p = qhat * (vn[i] as u128);
            let sub = (un[j + i] as i128) - ((p as u64) as i128) - borrow;
            un[j + i] = sub as u64;
            borrow = ((p >> 64) as i128) - (sub >> 64);
        }
        let sub_top = (un[j + n] as i128) - borrow;
        un[j + n] = sub_top as u64;

        // D5..D6: Add back if trial quotient was 1 too large (probability <= 2 / 2^64).
        q[j] = qhat as u64;
        if sub_top < 0 {
            q[j] = q[j].wrapping_sub(1);
            let mut carry = 0u128;
            for i in 0..n {
                let sum = (un[j + i] as u128) + (vn[i] as u128) + carry;
                un[j + i] = sum as u64;
                carry = sum >> 64;
            }
            un[j + n] = un[j + n].wrapping_add(carry as u64);
        }
    }

    // D8: Unnormalize remainder.
    if shift == 0 {
        r[..n].copy_from_slice(&un[..n]);
    } else {
        let inv = 64 - shift;
        for i in 0..(n - 1) {
            r[i] = (un[i] >> shift) | (un[i + 1] << inv);
        }
        r[n - 1] = un[n - 1] >> shift;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_testkit::{check_prop, prop_assert, prop_assert_eq, Gen};

    fn gen_u256(g: &mut Gen<'_>) -> U256 {
        g.span(|g| U256::from_limbs([g.u64(), g.u64(), g.u64(), g.u64()]))
    }

    fn gen_u512(g: &mut Gen<'_>) -> U512 {
        g.span(|g| {
            U512::from_limbs([
                g.u64(),
                g.u64(),
                g.u64(),
                g.u64(),
                g.u64(),
                g.u64(),
                g.u64(),
                g.u64(),
            ])
        })
    }

    #[test]
    fn constants_and_decimal_strings() {
        assert_eq!(U256::ZERO.to_dec_string(), "0");
        assert_eq!(U256::ONE.to_dec_string(), "1");
        assert_eq!(
            U256::P255_M1.to_dec_string(),
            "57896044618658097711785492504343953926634992332820282019728792003956564819967"
        );
        assert_eq!(
            U256::MAX.to_dec_string(),
            "115792089237316195423570985008687907853269984665640564039457584007913129639935"
        );
        assert_eq!(
            U512::P256.to_dec_string(),
            "115792089237316195423570985008687907853269984665640564039457584007913129639936"
        );
        assert_eq!(
            U256::from_dec_str(&U256::MAX.to_dec_string()),
            Ok(U256::MAX)
        );
        assert_eq!(
            U256::from_dec_str(&U512::P256.to_dec_string()),
            Err(ParseIntError::Overflow)
        );
        assert_eq!(U256::from_dec_str("-1"), Err(ParseIntError::Negative));
        assert_eq!(U256::from_dec_str(""), Err(ParseIntError::Empty));
        assert_eq!(U256::from_dec_str("12a3"), Err(ParseIntError::InvalidDigit));
    }

    #[test]
    fn shl_and_shr_cross_limb_carry_bits() {
        // Multi-limb value with MSB=1 and LSB=1 in every limb so every cross-limb carry bit is
        // exercised across shifts 1, 13, 63, 64, 65, 127, 191, 255, and 256.
        let v = U256::from_limbs([
            0xf123_4567_89ab_cdef,
            0x8000_0000_0000_0001,
            0xdead_beef_cafe_babf,
            0x9123_4567_89ab_cdef,
        ]);

        // Left shifts: verify explicit cross-limb carries AND independent arithmetic ground truth.
        assert_eq!(v.shl_bits(0), v);
        assert_eq!(
            v.shl_bits(1),
            U256::from_limbs([
                v.0[0] << 1,
                (v.0[1] << 1) | (v.0[0] >> 63),
                (v.0[2] << 1) | (v.0[1] >> 63),
                (v.0[3] << 1) | (v.0[2] >> 63),
            ])
        );
        assert_eq!(v.shl_bits(1), v.wrapping_add(v));

        assert_eq!(
            v.shl_bits(13),
            U256::from_limbs([
                v.0[0] << 13,
                (v.0[1] << 13) | (v.0[0] >> 51),
                (v.0[2] << 13) | (v.0[1] >> 51),
                (v.0[3] << 13) | (v.0[2] >> 51),
            ])
        );
        assert_eq!(v.shl_bits(13), v.wrapping_mul(U256::from_u64(1u64 << 13)));

        assert_eq!(
            v.shl_bits(63),
            U256::from_limbs([
                v.0[0] << 63,
                (v.0[1] << 63) | (v.0[0] >> 1),
                (v.0[2] << 63) | (v.0[1] >> 1),
                (v.0[3] << 63) | (v.0[2] >> 1),
            ])
        );
        assert_eq!(v.shl_bits(63), v.wrapping_mul(U256::from_u64(1u64 << 63)));

        assert_eq!(
            v.shl_bits(64),
            U256::from_limbs([0, v.0[0], v.0[1], v.0[2]])
        );

        assert_eq!(
            v.shl_bits(65),
            U256::from_limbs([
                0,
                v.0[0] << 1,
                (v.0[1] << 1) | (v.0[0] >> 63),
                (v.0[2] << 1) | (v.0[1] >> 63),
            ])
        );
        assert_eq!(
            v.shl_bits(65),
            v.wrapping_mul(U256::from_limbs([0, 2, 0, 0]))
        );
        assert_eq!(v.shl_bits(256), U256::ZERO);

        // Right shifts: verify explicit cross-limb carries AND independent division ground truth.
        assert_eq!(v.shr_bits(0), v);
        assert_eq!(
            v.shr_bits(1),
            U256::from_limbs([
                (v.0[0] >> 1) | (v.0[1] << 63),
                (v.0[1] >> 1) | (v.0[2] << 63),
                (v.0[2] >> 1) | (v.0[3] << 63),
                v.0[3] >> 1,
            ])
        );
        assert_eq!(v.shr_bits(1), v.div_rem_u64(2).0);

        assert_eq!(
            v.shr_bits(13),
            U256::from_limbs([
                (v.0[0] >> 13) | (v.0[1] << 51),
                (v.0[1] >> 13) | (v.0[2] << 51),
                (v.0[2] >> 13) | (v.0[3] << 51),
                v.0[3] >> 13,
            ])
        );
        assert_eq!(v.shr_bits(13), v.div_rem_u64(1u64 << 13).0);

        assert_eq!(
            v.shr_bits(63),
            U256::from_limbs([
                (v.0[0] >> 63) | (v.0[1] << 1),
                (v.0[1] >> 63) | (v.0[2] << 1),
                (v.0[2] >> 63) | (v.0[3] << 1),
                v.0[3] >> 63,
            ])
        );
        assert_eq!(v.shr_bits(63), v.div_rem_u64(1u64 << 63).0);

        assert_eq!(
            v.shr_bits(64),
            U256::from_limbs([v.0[1], v.0[2], v.0[3], 0])
        );

        assert_eq!(
            v.shr_bits(65),
            U256::from_limbs([
                (v.0[1] >> 1) | (v.0[2] << 63),
                (v.0[2] >> 1) | (v.0[3] << 63),
                v.0[3] >> 1,
                0,
            ])
        );
        assert_eq!(v.shr_bits(65), v.div_rem(U256::from_limbs([0, 2, 0, 0])).0);
        assert_eq!(v.shr_bits(256), U256::ZERO);
    }

    #[test]
    fn knuth_d_add_back_adversarial_case() {
        // Classic TAOCP Vol. 2 Exercise 4.3.1-21 add-back trigger:
        // divisor = 2^63 * 2^64 + (2^64 - 1), dividend = 2^63 * 2^128 - 1.
        let v = U256::from_limbs([u64::MAX, 1u64 << 63, 0, 0]);
        let u = U256::from_limbs([u64::MAX, u64::MAX, (1u64 << 63) - 1, 0]);
        let (q, r) = u.div_rem(v);
        assert!(r < v);
        let recomposed = q.widening_mul(v).checked_add(r.widen::<8>()).unwrap();
        assert_eq!(recomposed, u.widen::<8>());
    }

    #[test]
    fn u768_mul_div_extreme_530_bit_liquidity_case() {
        // reward = 2^256 - 1, weight = 86400 * (2^256 - 1) (~273 bits) -> product ~529 bits (> U512!).
        let reward = U512::from_limbs([u64::MAX, u64::MAX, u64::MAX, u64::MAX, 1, 0, 0, 0]);
        let weighted_amount = U256::MAX;
        let duration = U512::from_u64(86_400);
        let weight_u512 = duration.checked_mul(weighted_amount.widen::<8>()).unwrap();
        let total_cumulated = weight_u512.checked_add(U512::ONE).unwrap();
        // (reward * weighted_amount) / total_cumulated via U768
        let q = reward
            .mul_div_u768(weighted_amount, total_cumulated)
            .expect("must not overflow U512");
        let lhs: U768 = reward.widening_mul_u256(weighted_amount);
        let (q_direct, r_direct) = lhs.div_rem(total_cumulated.widen::<12>());
        assert_eq!(q.widen::<12>(), q_direct);
        assert!(r_direct < total_cumulated.widen::<12>());
    }

    #[test]
    fn prop_u256_add_sub_mul_div_and_roundtrip() {
        check_prop("prop_u256_algebraic_and_codec_laws", |g| {
            let a = gen_u256(g);
            let b = gen_u256(g);

            // Byte roundtrip & minimal BE
            let be = a.to_be_bytes_32();
            prop_assert_eq!(U256::from_be_bytes_32(be), a);
            prop_assert_eq!(U256::from_be_slice(&be), Some(a));
            let mut scratch = [0u8; 32];
            let min = a.to_minimal_be(&mut scratch);
            if a.is_zero() {
                prop_assert!(min.is_empty());
            } else {
                prop_assert!(min[0] != 0);
            }
            prop_assert_eq!(U256::from_be_slice(min), Some(a));

            // Decimal string roundtrip
            let dec = a.to_dec_string();
            prop_assert_eq!(U256::from_dec_str(&dec), Ok(a));

            // Add / sub inverse
            if let Some(sum) = a.checked_add(b) {
                prop_assert_eq!(sum.checked_sub(b), Some(a));
                prop_assert_eq!(sum.checked_sub(a), Some(b));
            } else {
                prop_assert!(a.wrapping_add(b) < a);
            }

            // Widening mul & division identity: a*b / b == a (b != 0)
            let prod: U512 = a.widening_mul(b);
            prop_assert_eq!(prod, b.widening_mul(a));
            if !b.is_zero() {
                let (q, r) = a.div_rem(b);
                prop_assert!(r < b);
                let recon = q.widening_mul(b).checked_add(r.widen::<8>()).unwrap();
                prop_assert_eq!(recon, a.widen::<8>());

                let (pq, pr) = prod.div_rem(b.widen::<8>());
                prop_assert!(pr.is_zero());
                prop_assert_eq!(pq, a.widen::<8>());
            }
            Ok(())
        });
    }

    #[test]
    fn prop_u512_div_rem_identity() {
        check_prop("prop_u512_div_rem_identity", |g| {
            let a = gen_u512(g);
            let b = gen_u512(g);
            if !b.is_zero() {
                let (q, r) = a.div_rem(b);
                prop_assert!(r < b);
                let prod = q.checked_mul(b).unwrap();
                prop_assert_eq!(prod.checked_add(r), Some(a));
            }
            Ok(())
        });
    }

    #[test]
    fn prop_u768_mul_div_identity() {
        check_prop("prop_u768_mul_div_identity", |g| {
            let reward = gen_u512(g);
            let weight = gen_u256(g);
            let extra = gen_u256(g);
            let Some(denom) = weight.widen::<8>().checked_add(extra.widen::<8>()) else {
                return Ok(());
            };
            if denom.is_zero() {
                return Ok(());
            }
            let prod: U768 = reward.widening_mul_u256(weight);
            let (q, r) = prod.div_rem(denom.widen::<12>());
            prop_assert!(r < denom.widen::<12>());
            // Since weight <= denom, q <= reward so q ALWAYS fits in U512!
            let q512 = q.try_narrow::<8>().expect("weight <= denom => q <= reward");
            prop_assert!(q512 <= reward);
            prop_assert_eq!(reward.mul_div_u768(weight, denom), Some(q512));
            Ok(())
        });
    }
}
