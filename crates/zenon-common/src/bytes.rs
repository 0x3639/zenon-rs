//! Big-endian byte codecs for integers, `U256`, `I512`, and `WireInt` values, hex helpers,
//! and slice joining.
//!
//! 1:1 port of Go `common/bytes.go` onto v2 stack/wire arithmetic primitives (`docs/NUMERIC_BOUNDS.md`).

#![forbid(unsafe_code)]

use crate::encoding::hex;
use crate::math::{WireInt, I512, U256};

/// Concatenates `slices` into a newly allocated `Vec<u8>`, in argument order.
#[must_use]
pub fn join_bytes(slices: &[&[u8]]) -> Vec<u8> {
    let total_len: usize = slices.iter().map(|s| s.len()).sum();
    let mut out = Vec::with_capacity(total_len);
    for slice in slices {
        out.extend_from_slice(slice);
    }
    out
}

/// Encodes `x` as exactly 4 bytes in big-endian order.
#[inline]
#[must_use]
pub const fn uint32_to_bytes(x: u32) -> [u8; 4] {
    x.to_be_bytes()
}

/// Encodes `height` as exactly 8 bytes in big-endian order;
/// big-endian keeps numerically ordered keys byte-ordered in storage.
#[inline]
#[must_use]
pub const fn uint64_to_bytes(height: u64) -> [u8; 8] {
    height.to_be_bytes()
}

/// Decodes the first 8 bytes as a big-endian `u64`, reversing [`uint64_to_bytes`].
///
/// # Panics
/// Panics if `bytes.len() < 8`, matching Go's `binary.BigEndian.Uint64`.
#[inline]
#[must_use]
pub fn bytes_to_uint64(bytes: &[u8]) -> u64 {
    assert!(
        bytes.len() >= 8,
        "bytes_to_uint64 requires at least 8 bytes, got {}",
        bytes.len()
    );
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&bytes[..8]);
    u64::from_be_bytes(arr)
}

/// Safe variant of [`bytes_to_uint64`] returning `None` if `bytes.len() < 8`.
#[inline]
#[must_use]
pub fn try_bytes_to_uint64(bytes: &[u8]) -> Option<u64> {
    let slice = bytes.get(..8)?;
    let mut arr = [0u8; 8];
    arr.copy_from_slice(slice);
    Some(u64::from_be_bytes(arr))
}

/// Encodes a [`U256`] as a fixed 32-byte big-endian array on the stack (`0` allocations).
#[inline]
#[must_use]
pub const fn u256_to_bytes(value: U256) -> [u8; 32] {
    value.to_be_bytes_32()
}

/// Decodes an unsigned big-endian byte slice into a [`U256`], returning `None` if the value
/// exceeds `2^256 - 1` (after ignoring leading zero bytes).
#[inline]
#[must_use]
pub fn bytes_to_u256(bytes: &[u8]) -> Option<U256> {
    U256::from_be_slice(bytes)
}

/// Encodes a [`U256`] as its minimal unsigned big-endian bytes (`0` -> empty `Vec<u8>`),
/// matching Go's `(*big.Int).Bytes()`.
#[must_use]
pub fn u256_to_minimal_bytes(value: U256) -> Vec<u8> {
    let mut scratch = [0u8; 32];
    value.to_minimal_be(&mut scratch).to_vec()
}

/// Encodes an [`I512`]'s unsigned magnitude as minimal big-endian bytes (`0` -> empty `Vec<u8>`),
/// matching Go's `(*big.Int).Bytes()`.
#[must_use]
pub fn i512_to_minimal_bytes(value: &I512) -> Vec<u8> {
    let mut scratch = [0u8; 64];
    value.mag.to_minimal_be(&mut scratch).to_vec()
}

/// Encodes a [`WireInt`] as its big-endian absolute value left-padded with zeros to 32 bytes.
///
/// Values wider than 32 bytes are returned at their natural length, NOT truncated.
/// Zero encodes as 32 zero bytes. Sign is ignored, matching Go's `common.BigIntToBytes`
/// (`common.LeftPadBytes(x.Bytes(), 32)`).
#[inline]
#[must_use]
pub fn wire_int_to_bytes(value: &WireInt) -> Vec<u8> {
    value.to_bytes32_or_full()
}

/// Encodes an optional [`WireInt`] using [`wire_int_to_bytes`], treating `None` (Go `nil`)
/// identically to zero (32 zero bytes).
#[inline]
#[must_use]
pub fn opt_wire_int_to_bytes(value: Option<&WireInt>) -> Vec<u8> {
    match value {
        Some(v) => v.to_bytes32_or_full(),
        None => vec![0u8; 32],
    }
}

/// Encodes a [`WireInt`] as its minimal unsigned big-endian magnitude bytes, matching Go's
/// `(*big.Int).Bytes()`: zero encodes as an **empty** `Vec<u8>`, non-zero values have no
/// leading zero bytes.
#[inline]
#[must_use]
pub fn wire_int_to_minimal_bytes(value: &WireInt) -> Vec<u8> {
    value.to_minimal_be()
}

/// Interprets `bytes` as a big-endian unsigned integer, reversing [`wire_int_to_bytes`].
/// Empty input decodes to `0`.
#[inline]
#[must_use]
pub fn bytes_to_wire_int(bytes: &[u8]) -> WireInt {
    WireInt::from_be_unsigned(bytes)
}

/// Truncating low-64-bit magnitude extraction matching Go's `(*big.Int).Uint64()`:
/// returns `|x| mod 2^64` (ignoring sign), never failing when `|x| > u64::MAX`.
#[inline]
#[must_use]
pub fn wire_int_to_u64_truncating(value: &WireInt) -> u64 {
    value.low_u64()
}

/// Truncating signed 64-bit extraction matching Go's `(*big.Int).Int64()`.
#[inline]
#[must_use]
pub fn wire_int_to_i64_truncating(value: &WireInt) -> i64 {
    value.low_i64()
}

/// Returns `true` if `c` is a valid ASCII hexadecimal character (`0-9`, `a-f`, `A-F`).
#[inline]
#[must_use]
pub const fn is_hex_character(c: u8) -> bool {
    hex::is_hex_char(c)
}

/// Returns `true` if `s` has even length and consists solely of ASCII hex characters.
#[inline]
#[must_use]
pub fn is_hex(s: &str) -> bool {
    hex::is_hex(s)
}

/// Parses a base-10 decimal integer string into a [`WireInt`], returning `0` when the string
/// is empty or cannot be parsed (matching Go `common.StringToBigInt` / `SetString(str, 10)`).
#[must_use]
pub fn string_to_wire_int(s: &str) -> WireInt {
    WireInt::from_dec_str(s).unwrap_or(WireInt::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{U256_MAX, U256_P255_M1, U512_P256};

    #[test]
    fn join_and_integer_codecs() {
        assert_eq!(join_bytes(&[]), Vec::<u8>::new());
        assert_eq!(join_bytes(&[b"ab", b"", b"cd"]), b"abcd".to_vec());

        assert_eq!(uint32_to_bytes(0x01020304), [1, 2, 3, 4]);
        assert_eq!(
            uint64_to_bytes(0x0102030405060708),
            [1, 2, 3, 4, 5, 6, 7, 8]
        );
        assert_eq!(
            bytes_to_uint64(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]),
            0x0102030405060708
        );
        assert_eq!(try_bytes_to_uint64(&[1, 2, 3]), None);
    }

    #[test]
    fn wire_int_padding_and_roundtrip() {
        assert_eq!(opt_wire_int_to_bytes(None), vec![0u8; 32]);
        assert_eq!(wire_int_to_bytes(&WireInt::ZERO), vec![0u8; 32]);
        assert_eq!(wire_int_to_minimal_bytes(&WireInt::ZERO), Vec::<u8>::new());

        let one = WireInt::from_u64(1);
        let mut expected_one = vec![0u8; 32];
        expected_one[31] = 1;
        assert_eq!(wire_int_to_bytes(&one), expected_one);
        assert_eq!(bytes_to_wire_int(&expected_one), one);
        assert_eq!(bytes_to_wire_int(&[]), WireInt::ZERO);

        assert_eq!(
            wire_int_to_bytes(&WireInt::from_u256(U256_P255_M1)).len(),
            32
        );
        assert_eq!(
            wire_int_to_bytes(&WireInt::from_u256(U256_MAX)),
            vec![0xffu8; 32]
        );
        assert_eq!(u256_to_bytes(U256_MAX), [0xffu8; 32]);
        assert_eq!(bytes_to_u256(&[0xffu8; 32]), Some(U256_MAX));
        assert_eq!(u256_to_minimal_bytes(U256::ZERO), Vec::<u8>::new());

        let p256_wire = WireInt::from_i512(I512::from_uint(U512_P256));
        let p256 = wire_int_to_bytes(&p256_wire);
        assert_eq!(p256.len(), 33);
        assert_eq!(p256[0], 1);
        assert!(p256[1..].iter().all(|&b| b == 0));
        assert_eq!(bytes_to_wire_int(&p256), p256_wire);
        assert_eq!(bytes_to_u256(&p256), None);
    }

    #[test]
    fn hex_and_string_parsing() {
        assert!(is_hex(""));
        assert!(is_hex("0123456789abcdefABCDEF"));
        assert!(!is_hex("abc"));
        assert!(!is_hex("0x12"));
        assert!(!is_hex("zz"));

        assert_eq!(string_to_wire_int(""), WireInt::ZERO);
        assert_eq!(string_to_wire_int("0"), WireInt::ZERO);
        assert_eq!(string_to_wire_int("12345"), WireInt::from_u64(12345));
        assert_eq!(string_to_wire_int("+42"), WireInt::from_u64(42));
        assert_eq!(string_to_wire_int("-42"), WireInt::from_i64(-42));
        assert_eq!(string_to_wire_int("1_000"), WireInt::ZERO);
        assert_eq!(string_to_wire_int(" 10"), WireInt::ZERO);
        assert_eq!(string_to_wire_int("abc"), WireInt::ZERO);
    }

    #[test]
    fn truncating_u64_matches_go() {
        let two_pow_64 = WireInt::from_u256(U256::from_u128(1u128 << 64));
        assert_eq!(wire_int_to_u64_truncating(&two_pow_64), 0);
        let two_pow_64_plus_2 = WireInt::from_u256(U256::from_u128((1u128 << 64) + 2));
        assert_eq!(wire_int_to_u64_truncating(&two_pow_64_plus_2), 2);
        // Go `big.NewInt(-1).Uint64()` returns `low64(x.abs) == 1` (ignores sign).
        assert_eq!(wire_int_to_u64_truncating(&WireInt::from_i64(-1)), 1);
        assert_eq!(wire_int_to_u64_truncating(&WireInt::from_i64(-42)), 42);
        // Signed `Int64()` preserves sign.
        assert_eq!(wire_int_to_i64_truncating(&WireInt::from_i64(-1)), -1);
        assert_eq!(wire_int_to_i64_truncating(&WireInt::from_i64(-42)), -42);
    }
}
