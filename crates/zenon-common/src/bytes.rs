//! Big-endian byte codecs for integers and `BigInt` values, hex helpers, and slice joining.
//!
//! 1:1 port of Go `common/bytes.go`.

use num_bigint::{BigInt, Sign};
use num_traits::Zero;

/// Concatenates `slices` into a newly allocated `Vec<u8>`, in argument order.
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
pub fn uint32_to_bytes(x: u32) -> [u8; 4] {
    x.to_be_bytes()
}

/// Encodes `height` as exactly 8 bytes in big-endian order;
/// big-endian keeps numerically ordered keys byte-ordered in LSM storage.
#[inline]
pub fn uint64_to_bytes(height: u64) -> [u8; 8] {
    height.to_be_bytes()
}

/// Decodes the first 8 bytes as a big-endian `u64`, reversing [`uint64_to_bytes`].
///
/// # Panics
/// Panics if `bytes.len() < 8`, matching Go's `binary.BigEndian.Uint64`.
#[inline]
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
pub fn try_bytes_to_uint64(bytes: &[u8]) -> Option<u64> {
    let slice = bytes.get(..8)?;
    let mut arr = [0u8; 8];
    arr.copy_from_slice(slice);
    Some(u64::from_be_bytes(arr))
}

/// Encodes a `BigInt` as its big-endian absolute value left-padded with zeros to 32 bytes.
///
/// Values wider than 32 bytes are returned at their natural length, NOT truncated.
/// Zero encodes as 32 zero bytes. Sign is ignored, matching Go's `common.BigIntToBytes`
/// (`common.LeftPadBytes(x.Bytes(), 32)`).
pub fn big_int_to_bytes(value: &BigInt) -> Vec<u8> {
    if value.is_zero() {
        return vec![0u8; 32];
    }
    let (_, raw) = value.to_bytes_be();
    if raw.len() >= 32 {
        return raw;
    }
    let mut out = vec![0u8; 32];
    out[32 - raw.len()..].copy_from_slice(&raw);
    out
}

/// Encodes an optional `BigInt` using [`big_int_to_bytes`], treating `None` (Go `nil`)
/// identically to zero (32 zero bytes).
pub fn opt_big_int_to_bytes(value: Option<&BigInt>) -> Vec<u8> {
    match value {
        Some(v) => big_int_to_bytes(v),
        None => vec![0u8; 32],
    }
}

/// Encodes a `BigInt` as its minimal unsigned big-endian magnitude bytes, matching Go's
/// `(*big.Int).Bytes()`: zero encodes as an **empty** `Vec<u8>`, non-zero values have no
/// leading zero bytes.
///
/// Used by consensus Protobuf weights (`PillarDelegationProto.weight`,
/// `ConsensusPointProto.totalWeight`, `ProducerDetailProto.weight`) and RLP `AccountBlock.Amount`.
pub fn big_int_to_minimal_bytes(value: &BigInt) -> Vec<u8> {
    if value.is_zero() {
        return Vec::new();
    }
    value.to_bytes_be().1
}

/// Interprets `bytes` as a big-endian unsigned integer, reversing [`big_int_to_bytes`].
/// Empty input decodes to `0`.
pub fn bytes_to_big_int(bytes: &[u8]) -> BigInt {
    if bytes.is_empty() {
        BigInt::ZERO
    } else {
        BigInt::from_bytes_be(Sign::Plus, bytes)
    }
}

/// Truncating low-64-bit magnitude extraction matching Go's `(*big.Int).Uint64()`:
/// returns `|x| mod 2^64` (ignoring sign, matching `math/big/int.go`: `low64(x.abs)`),
/// never failing when `|x| > u64::MAX`.
pub fn big_int_to_u64_truncating(value: &BigInt) -> u64 {
    value.iter_u64_digits().next().unwrap_or(0)
}

/// Truncating signed 64-bit extraction matching Go's `(*big.Int).Int64()`.
pub fn big_int_to_i64_truncating(value: &BigInt) -> i64 {
    let low = value.iter_u64_digits().next().unwrap_or(0);
    if value.sign() == Sign::Minus {
        low.wrapping_neg() as i64
    } else {
        low as i64
    }
}

/// Returns `true` if `c` is a valid ASCII hexadecimal character (`0-9`, `a-f`, `A-F`).
#[inline]
pub fn is_hex_character(c: u8) -> bool {
    c.is_ascii_hexdigit()
}

/// Returns `true` if `s` has even length and consists solely of ASCII hex characters.
pub fn is_hex(s: &str) -> bool {
    if !s.len().is_multiple_of(2) {
        return false;
    }
    s.bytes().all(is_hex_character)
}

/// Parses a base-10 decimal integer string into a `BigInt`, returning `0` when the string
/// is empty or cannot be parsed (matching Go `common.StringToBigInt` / `SetString(str, 10)`).
pub fn string_to_big_int(s: &str) -> BigInt {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return BigInt::ZERO;
    }
    let digits = if bytes[0] == b'+' || bytes[0] == b'-' {
        &bytes[1..]
    } else {
        bytes
    };
    if digits.is_empty() || !digits.iter().all(|b| b.is_ascii_digit()) {
        return BigInt::ZERO;
    }
    BigInt::parse_bytes(bytes, 10).unwrap_or(BigInt::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{BIG_P255_M1, BIG_P256, BIG_P256_M1};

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
    fn big_int_padding_and_roundtrip() {
        assert_eq!(opt_big_int_to_bytes(None), vec![0u8; 32]);
        assert_eq!(big_int_to_bytes(&BigInt::ZERO), vec![0u8; 32]);
        assert_eq!(big_int_to_minimal_bytes(&BigInt::ZERO), Vec::<u8>::new());

        let one = BigInt::from(1u64);
        let mut expected_one = vec![0u8; 32];
        expected_one[31] = 1;
        assert_eq!(big_int_to_bytes(&one), expected_one);
        assert_eq!(bytes_to_big_int(&expected_one), one);
        assert_eq!(bytes_to_big_int(&[]), BigInt::ZERO);

        assert_eq!(big_int_to_bytes(&BIG_P255_M1).len(), 32);
        assert_eq!(big_int_to_bytes(&BIG_P256_M1), vec![0xffu8; 32]);

        let p256 = big_int_to_bytes(&BIG_P256);
        assert_eq!(p256.len(), 33);
        assert_eq!(p256[0], 1);
        assert!(p256[1..].iter().all(|&b| b == 0));
        assert_eq!(bytes_to_big_int(&p256), *BIG_P256);
    }

    #[test]
    fn hex_and_string_parsing() {
        assert!(is_hex(""));
        assert!(is_hex("0123456789abcdefABCDEF"));
        assert!(!is_hex("abc"));
        assert!(!is_hex("0x12"));
        assert!(!is_hex("zz"));

        assert_eq!(string_to_big_int(""), BigInt::ZERO);
        assert_eq!(string_to_big_int("0"), BigInt::ZERO);
        assert_eq!(string_to_big_int("12345"), BigInt::from(12345));
        assert_eq!(string_to_big_int("+42"), BigInt::from(42));
        assert_eq!(string_to_big_int("-42"), BigInt::from(-42));
        assert_eq!(string_to_big_int("1_000"), BigInt::ZERO);
        assert_eq!(string_to_big_int(" 10"), BigInt::ZERO);
        assert_eq!(string_to_big_int("abc"), BigInt::ZERO);
    }

    #[test]
    fn truncating_u64_matches_go() {
        let two_pow_64 = BigInt::from(1u128 << 64);
        assert_eq!(big_int_to_u64_truncating(&two_pow_64), 0);
        assert_eq!(
            big_int_to_u64_truncating(&(two_pow_64.clone() + BigInt::from(2u64))),
            2
        );
        // Go `big.NewInt(-1).Uint64()` returns `low64(x.abs) == 1` (ignores sign).
        assert_eq!(big_int_to_u64_truncating(&BigInt::from(-1i64)), 1);
        assert_eq!(big_int_to_u64_truncating(&BigInt::from(-42i64)), 42);
        // Signed `Int64()` preserves sign.
        assert_eq!(big_int_to_i64_truncating(&BigInt::from(-1i64)), -1);
        assert_eq!(big_int_to_i64_truncating(&BigInt::from(-42i64)), -42);
    }
}
