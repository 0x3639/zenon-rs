//! Wire-exact arbitrary-width signed integer ([`WireInt`]) for untrusted wire/JSON/genesis
//! boundaries (`AccountBlock.amount`, `GenesisConfig`).
//!
//! Stores 99.9999% of inputs inline as a stack [`U256`] + sign bit (`0` heap allocations),
//! falling back to a canonical minimal big-endian `Box<[u8]>` strictly when `|x| >= 2^256`.
//! This guarantees:
//! 1. `BigIntToBytes` never truncates values `>= 2^256` (`PORTING.md` §4).
//! 2. Negative values (`"-100"`) survive JSON/wire parsing so `VerifierError::AbAmountNegative`,
//!    `NomError::NegativeAmount`, and `GenesisError::InvalidAmount` are reported as go-zenon-v1 does.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::int::I512;
use super::uint::{ParseIntError, U256};

/// Wire-exact signed integer: stack-inline [`U256`] for `|x| < 2^256`, heap fallback ONLY for
/// `|x| >= 2^256`.
#[derive(Clone, Eq, PartialEq, Hash)]
pub enum WireInt {
    /// Inline magnitude `< 2^256`. Canonical invariant: `mag.is_zero() => !neg`.
    Inline { neg: bool, mag: U256 },
    /// Oversized magnitude `>= 2^256`. Canonical invariant: `mag_be.len() > 32 && mag_be[0] != 0`.
    Oversized { neg: bool, mag_be: Box<[u8]> },
}

impl Default for WireInt {
    #[inline]
    fn default() -> Self {
        Self::ZERO
    }
}

impl WireInt {
    /// Canonical zero (`0`).
    pub const ZERO: Self = Self::Inline {
        neg: false,
        mag: U256::ZERO,
    };

    /// Returns canonical zero (`0`).
    #[inline]
    #[must_use]
    pub const fn zero() -> Self {
        Self::ZERO
    }

    /// Constructs a non-negative inline [`WireInt`] from a `u64`.
    #[inline]
    #[must_use]
    pub const fn from_u64(v: u64) -> Self {
        Self::Inline {
            neg: false,
            mag: U256::from_u64(v),
        }
    }

    /// Constructs a signed inline [`WireInt`] from an `i64`.
    #[inline]
    #[must_use]
    pub const fn from_i64(v: i64) -> Self {
        if v == 0 {
            Self::ZERO
        } else {
            Self::Inline {
                neg: v < 0,
                mag: U256::from_u64(v.unsigned_abs()),
            }
        }
    }

    /// Constructs a non-negative inline [`WireInt`] from a [`U256`].
    #[inline]
    #[must_use]
    pub const fn from_u256(mag: U256) -> Self {
        Self::Inline { neg: false, mag }
    }

    /// Constructs a [`WireInt`] from an [`I512`], staying inline when `|v| < 2^256`.
    #[must_use]
    pub fn from_i512(v: I512) -> Self {
        if v.is_zero() {
            return Self::ZERO;
        }
        if let Some(u) = v.mag.try_narrow::<4>() {
            Self::Inline { neg: v.neg, mag: u }
        } else {
            let mut scratch = [0u8; 64];
            let min = v.mag.to_minimal_be(&mut scratch);
            Self::Oversized {
                neg: v.neg,
                mag_be: min.to_vec().into_boxed_slice(),
            }
        }
    }

    /// Decodes an unsigned big-endian byte slice (leading zero bytes stripped; empty -> `0`).
    #[must_use]
    pub fn from_be_unsigned(bytes: &[u8]) -> Self {
        Self::from_be_signed_mag(false, bytes)
    }

    /// Decodes a signed magnitude from a big-endian byte slice (leading zeros stripped).
    #[must_use]
    pub fn from_be_signed_mag(neg: bool, bytes: &[u8]) -> Self {
        let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
        let sig = &bytes[first_nz..];
        if sig.is_empty() {
            return Self::ZERO;
        }
        if let Some(mag) = U256::from_be_slice(sig) {
            Self::Inline { neg, mag }
        } else {
            Self::Oversized {
                neg,
                mag_be: sig.to_vec().into_boxed_slice(),
            }
        }
    }

    /// Returns `true` if `self == 0`.
    #[inline]
    #[must_use]
    pub const fn is_zero(&self) -> bool {
        matches!(self, Self::Inline { mag, .. } if mag.is_zero())
    }

    /// Returns `true` if `self < 0`.
    #[inline]
    #[must_use]
    pub const fn is_negative(&self) -> bool {
        match self {
            Self::Inline { neg, mag } => *neg && !mag.is_zero(),
            Self::Oversized { neg, .. } => *neg,
        }
    }

    /// Returns `true` if `self > 0`.
    #[inline]
    #[must_use]
    pub const fn is_positive(&self) -> bool {
        match self {
            Self::Inline { neg, mag } => !*neg && !mag.is_zero(),
            Self::Oversized { neg, .. } => !*neg,
        }
    }

    /// Returns `true` if `|self| >= 2^256`.
    #[inline]
    #[must_use]
    pub const fn is_oversized(&self) -> bool {
        matches!(self, Self::Oversized { .. })
    }

    /// Returns `Some(U256)` iff `0 <= self < 2^256`.
    #[inline]
    #[must_use]
    pub const fn as_u256(&self) -> Option<U256> {
        match self {
            Self::Inline { neg: false, mag } => Some(*mag),
            Self::Inline { neg: true, mag } if mag.is_zero() => Some(U256::ZERO),
            _ => None,
        }
    }

    /// Returns the 32-byte big-endian magnitude on the stack if `|self| < 2^256`, or `None` if
    /// oversized. Zero-allocation fast path for canonical `AccountBlock::compute_hash`.
    #[inline]
    #[must_use]
    pub const fn to_bytes32_inline(&self) -> Option<[u8; 32]> {
        match self {
            Self::Inline { mag, .. } => Some(mag.to_be_bytes_32()),
            Self::Oversized { .. } => None,
        }
    }

    /// Encodes `|self|` as 32-byte left-padded big-endian bytes when `<= 32` bytes, or full
    /// untruncated big-endian bytes when `> 32` bytes (matching Go `common.BigIntToBytes`).
    #[must_use]
    pub fn to_bytes32_or_full(&self) -> Vec<u8> {
        match self {
            Self::Inline { mag, .. } => mag.to_be_bytes_32().to_vec(),
            Self::Oversized { mag_be, .. } => mag_be.to_vec(),
        }
    }

    /// Encodes `|self|` as minimal unsigned big-endian bytes (`0 -> vec![]`), matching Go
    /// `(*big.Int).Bytes()`.
    #[must_use]
    pub fn to_minimal_be(&self) -> Vec<u8> {
        match self {
            Self::Inline { mag, .. } => {
                let mut scratch = [0u8; 32];
                mag.to_minimal_be(&mut scratch).to_vec()
            }
            Self::Oversized { mag_be, .. } => mag_be.to_vec(),
        }
    }

    /// Returns `|self| mod 2^64` (ignoring sign), matching Go `(*big.Int).Uint64()`.
    #[must_use]
    pub fn low_u64(&self) -> u64 {
        match self {
            Self::Inline { mag, .. } => mag.low_u64(),
            Self::Oversized { mag_be, .. } => {
                let n = mag_be.len();
                let mut arr = [0u8; 8];
                arr.copy_from_slice(&mag_be[n - 8..]);
                u64::from_be_bytes(arr)
            }
        }
    }

    /// Returns truncating signed 64-bit integer matching Go `(*big.Int).Int64()`.
    #[must_use]
    pub fn low_i64(&self) -> i64 {
        let low = self.low_u64();
        if self.is_negative() {
            low.wrapping_neg() as i64
        } else {
            low as i64
        }
    }

    /// Strictly parses an arbitrarily wide signed base-10 decimal integer string
    /// (optional leading `+` or `-`, followed by `[0-9]+`).
    pub fn from_dec_str(s: &str) -> Result<Self, ParseIntError> {
        let bytes = s.as_bytes();
        if bytes.is_empty() {
            return Err(ParseIntError::Empty);
        }
        let (neg, digits_str) = match bytes[0] {
            b'-' => (true, &s[1..]),
            b'+' => (false, &s[1..]),
            _ => (false, s),
        };
        let digits = digits_str.as_bytes();
        if digits.is_empty() {
            return Err(ParseIntError::Empty);
        }
        if !digits.iter().all(u8::is_ascii_digit) {
            return Err(ParseIntError::InvalidDigit);
        }

        // Fast inline path for U256 (<= 77 digits guaranteed to fit, 78 may fit).
        if let Ok(mag) = U256::from_dec_str(digits_str) {
            return Ok(if mag.is_zero() {
                Self::ZERO
            } else {
                Self::Inline { neg, mag }
            });
        }

        // Rare oversized path (>= 2^256): convert arbitrary-length decimal to big-endian bytes
        // using base-10^9 chunks over little-endian u32 words.
        const CHUNK_BASE: u64 = 1_000_000_000;
        const CHUNK_LEN: usize = 9;
        let first_nz = digits
            .iter()
            .position(|&b| b != b'0')
            .unwrap_or(digits.len());
        let sig = &digits[first_nz..];
        let mut words: Vec<u32> = Vec::with_capacity(sig.len() / 9 + 2);
        let mut pos = 0usize;
        while pos < sig.len() {
            let end = (pos + CHUNK_LEN).min(sig.len());
            let mut val = 0u64;
            let mut mult = 1u64;
            for &b in &sig[pos..end] {
                val = val * 10 + u64::from(b - b'0');
                mult *= 10;
            }
            let base = if end - pos == CHUNK_LEN {
                CHUNK_BASE
            } else {
                mult
            };
            let mut carry = val;
            for w in &mut words {
                let cur = u64::from(*w) * base + carry;
                *w = cur as u32;
                carry = cur >> 32;
            }
            while carry != 0 {
                words.push(carry as u32);
                carry >>= 32;
            }
            pos = end;
        }

        let mut be = Vec::with_capacity(words.len() * 4);
        for &w in words.iter().rev() {
            be.extend_from_slice(&w.to_be_bytes());
        }
        Ok(Self::from_be_signed_mag(neg, &be))
    }

    /// Lossy Go `common.StringToBigInt` parser: returns [`Self::ZERO`] when empty or invalid.
    #[must_use]
    pub fn from_go_string(s: &str) -> Self {
        Self::from_dec_str(s).unwrap_or(Self::ZERO)
    }

    /// Formats `self` as a canonical signed base-10 decimal string (`"-0"` never emitted).
    #[must_use]
    pub fn to_dec_string(&self) -> String {
        match self {
            Self::Inline { neg, mag } => {
                if *neg && !mag.is_zero() {
                    format!("-{}", mag.to_dec_string())
                } else {
                    mag.to_dec_string()
                }
            }
            Self::Oversized { neg, mag_be } => {
                // Convert canonical big-endian bytes to base-10^9 chunks.
                const CHUNK_BASE: u64 = 1_000_000_000;
                // Pack into big-endian u32 limbs.
                let pad = (4 - (mag_be.len() % 4)) % 4;
                let mut words = Vec::with_capacity((mag_be.len() + pad) / 4);
                let mut i = 0usize;
                if pad > 0 {
                    let take = 4 - pad;
                    let mut w = 0u32;
                    for &b in &mag_be[..take] {
                        w = (w << 8) | u32::from(b);
                    }
                    words.push(w);
                    i = take;
                }
                while i < mag_be.len() {
                    words.push(u32::from_be_bytes([
                        mag_be[i],
                        mag_be[i + 1],
                        mag_be[i + 2],
                        mag_be[i + 3],
                    ]));
                    i += 4;
                }
                let mut chunks: Vec<u32> = Vec::with_capacity(words.len() + 2);
                while !words.is_empty() {
                    let mut rem = 0u64;
                    let words_len = words.len();
                    let mut first_nz = words_len;
                    for (idx, w) in words.iter_mut().enumerate() {
                        let cur = (rem << 32) | u64::from(*w);
                        let q = (cur / CHUNK_BASE) as u32;
                        rem = cur % CHUNK_BASE;
                        *w = q;
                        if q != 0 && first_nz == words_len {
                            first_nz = idx;
                        }
                    }
                    chunks.push(rem as u32);
                    words.drain(..first_nz);
                }
                use fmt::Write;
                let mut out = String::with_capacity(chunks.len() * 9 + 1);
                if *neg {
                    out.push('-');
                }
                if let Some(top) = chunks.pop() {
                    let _ = write!(out, "{top}");
                    for c in chunks.into_iter().rev() {
                        let _ = write!(out, "{c:09}");
                    }
                } else {
                    out.push('0');
                }
                out
            }
        }
    }

    /// Returns the number of base-10 digits in `|self|` (`0 -> 1`).
    #[must_use]
    pub fn digit_len(&self) -> usize {
        let s = self.to_dec_string();
        if s.starts_with('-') {
            s.len() - 1
        } else {
            s.len()
        }
    }
}

impl Ord for WireInt {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.is_negative(), other.is_negative()) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (neg, _) => {
                let mag_ord = match (self, other) {
                    (Self::Inline { mag: a, .. }, Self::Inline { mag: b, .. }) => a.cmp(b),
                    (Self::Inline { .. }, Self::Oversized { .. }) => Ordering::Less,
                    (Self::Oversized { .. }, Self::Inline { .. }) => Ordering::Greater,
                    (Self::Oversized { mag_be: a, .. }, Self::Oversized { mag_be: b, .. }) => {
                        a.len().cmp(&b.len()).then_with(|| a.cmp(b))
                    }
                };
                if neg {
                    mag_ord.reverse()
                } else {
                    mag_ord
                }
            }
        }
    }
}

impl PartialOrd for WireInt {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl From<u64> for WireInt {
    #[inline]
    fn from(v: u64) -> Self {
        Self::from_u64(v)
    }
}

impl From<i64> for WireInt {
    #[inline]
    fn from(v: i64) -> Self {
        Self::from_i64(v)
    }
}

impl From<U256> for WireInt {
    #[inline]
    fn from(v: U256) -> Self {
        Self::from_u256(v)
    }
}

impl FromStr for WireInt {
    type Err = ParseIntError;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_dec_str(s)
    }
}

impl fmt::Display for WireInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_dec_string())
    }
}

impl fmt::Debug for WireInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_dec_string())
    }
}

impl Serialize for WireInt {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_dec_string())
    }
}

impl<'de> Deserialize<'de> for WireInt {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct WireIntVisitor;

        impl Visitor<'_> for WireIntVisitor {
            type Value = WireInt;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a base-10 integer string or JSON integer")
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(WireInt::from_i64(v))
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(WireInt::from_u64(v))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                WireInt::from_dec_str(v).map_err(E::custom)
            }
        }

        deserializer.deserialize_any(WireIntVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_testkit::{check_prop, prop_assert, prop_assert_eq};

    #[test]
    fn inline_and_oversized_wire_semantics() {
        assert_eq!(WireInt::from_dec_str("-0"), Ok(WireInt::ZERO));
        assert!(!WireInt::from_dec_str("-0").unwrap().is_negative());

        let neg = WireInt::from_dec_str("-100").unwrap();
        assert!(neg.is_negative());
        assert_eq!(neg.as_u256(), None);
        assert_eq!(neg.to_dec_string(), "-100");
        // BigIntToBytes ignores sign:
        let mut expected = vec![0u8; 32];
        expected[31] = 100;
        assert_eq!(neg.to_bytes32_or_full(), expected);

        // 2^256 (33 bytes: [1, 0, ..., 0]) must NOT truncate!
        let p256_str =
            "115792089237316195423570985008687907853269984665640564039457584007913129639936";
        let p256 = WireInt::from_dec_str(p256_str).unwrap();
        assert!(p256.is_oversized());
        assert_eq!(p256.as_u256(), None);
        assert_eq!(p256.to_bytes32_inline(), None);
        let full = p256.to_bytes32_or_full();
        assert_eq!(full.len(), 33);
        assert_eq!(full[0], 1);
        assert!(full[1..].iter().all(|&b| b == 0));
        assert_eq!(p256.to_dec_string(), p256_str);
        assert_eq!(p256.digit_len(), 78);
        assert_eq!(WireInt::from_be_unsigned(&full), p256);

        // Negative oversized
        let neg_p256 = WireInt::from_dec_str(&format!("-{p256_str}")).unwrap();
        assert!(neg_p256.is_negative());
        assert!(neg_p256.is_oversized());
        assert_eq!(neg_p256.to_dec_string(), format!("-{p256_str}"));
        assert!(neg_p256 < neg);
        assert!(neg < WireInt::ZERO);
        assert!(WireInt::ZERO < p256);
    }

    #[test]
    fn wire_int_oversized_low_u64_and_low_i64() {
        // 40-byte oversized value (> 32B) with distinct non-palindromic high and low 8 bytes:
        // high 8 bytes = 0x0102_0304_0506_0708, low 8 bytes = 0x1122_3344_5566_7788.
        let mut be = vec![0xaa_u8; 40];
        be[..8].copy_from_slice(&0x0102_0304_0506_0708_u64.to_be_bytes());
        be[32..40].copy_from_slice(&0x1122_3344_5566_7788_u64.to_be_bytes());

        let pos = WireInt::from_be_unsigned(&be);
        assert!(pos.is_oversized());
        assert_eq!(pos.low_u64(), 0x1122_3344_5566_7788);
        assert_eq!(pos.low_i64(), 0x1122_3344_5566_7788_i64);

        // Negative oversized preserves magnitude low 64 bits for low_u64() (Go Uint64()) and
        // two's-complement negation for low_i64() (Go Int64()).
        let neg = WireInt::from_be_signed_mag(true, &be);
        assert!(neg.is_oversized());
        assert!(neg.is_negative());
        assert_eq!(neg.low_u64(), 0x1122_3344_5566_7788);
        assert_eq!(
            neg.low_i64(),
            0x1122_3344_5566_7788_u64.wrapping_neg() as i64
        );

        // 33-byte boundary (`2^256 + 0xdead_beef_cafe_babe`):
        let mut be33 = [0u8; 33];
        be33[0] = 1;
        be33[25..33].copy_from_slice(&0xdead_beef_cafe_babe_u64.to_be_bytes());
        let w33 = WireInt::from_be_unsigned(&be33);
        assert!(w33.is_oversized());
        assert_eq!(w33.low_u64(), 0xdead_beef_cafe_babe);
    }

    #[test]
    fn prop_wire_int_bytes_and_decimal_roundtrip() {
        check_prop("prop_wire_int_roundtrip", |g| {
            let neg = g.bool();
            let raw = g.bytes(0..=48);
            let w = WireInt::from_be_signed_mag(neg, &raw);
            let dec = w.to_dec_string();
            let parsed = WireInt::from_dec_str(&dec).map_err(|e| e.to_string())?;
            prop_assert_eq!(parsed, w);

            let min = w.to_minimal_be();
            if w.is_zero() {
                prop_assert!(min.is_empty());
                prop_assert!(!w.is_negative());
            } else {
                prop_assert!(min[0] != 0);
            }
            prop_assert_eq!(WireInt::from_be_signed_mag(w.is_negative(), &min), w);
            Ok(())
        });
    }
}
