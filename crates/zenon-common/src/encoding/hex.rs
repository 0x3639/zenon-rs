//! Branchless hexadecimal encoding and 256-entry lookup-table decoding.
//!
//! Zero external crates; `#![forbid(unsafe_code)]`.

#![forbid(unsafe_code)]

use std::fmt;

/// Error returned when decoding a hexadecimal string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HexError {
    /// Input hex string had an odd number of characters.
    OddLength(usize),
    /// Input contained a non-hex ASCII byte at byte offset `pos`.
    InvalidChar { pos: usize, byte: u8 },
    /// Decoded byte length did not match fixed target length `expected`.
    InvalidLength { expected: usize, got: usize },
}

impl fmt::Display for HexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OddLength(n) => write!(f, "hex string has odd length {n}"),
            Self::InvalidChar { pos, byte } => {
                write!(f, "invalid hex byte 0x{byte:02x} at position {pos}")
            }
            Self::InvalidLength { expected, got } => {
                write!(f, "invalid hex byte length: expected {expected}, got {got}")
            }
        }
    }
}

impl std::error::Error for HexError {}

const HEX_ENC: &[u8; 16] = b"0123456789abcdef";

const HEX_DEC_LUT: [u8; 256] = {
    let mut lut = [0xffu8; 256];
    let mut i = 0usize;
    while i < 10 {
        lut[(b'0' as usize) + i] = i as u8;
        i += 1;
    }
    let mut j = 0usize;
    while j < 6 {
        lut[(b'a' as usize) + j] = (10 + j) as u8;
        lut[(b'A' as usize) + j] = (10 + j) as u8;
        j += 1;
    }
    lut
};

/// Returns `true` if `b` is a valid ASCII hexadecimal digit (`0-9`, `a-f`, `A-F`).
#[inline]
#[must_use]
pub const fn is_hex_char(b: u8) -> bool {
    HEX_DEC_LUT[b as usize] != 0xff
}

/// Returns `true` if `s` has even length and consists solely of ASCII hex digits.
#[inline]
#[must_use]
pub fn is_hex(s: &str) -> bool {
    s.len().is_multiple_of(2) && s.bytes().all(is_hex_char)
}

/// Encodes a fixed-size byte array `[u8; N]` into a lowercase ASCII hex array `[u8; M]`
/// on the stack (`0` heap allocations; enforces `M == 2 * N` at compile time).
#[inline]
#[must_use]
pub const fn encode_hex_stack<const N: usize, const M: usize>(bytes: &[u8; N]) -> [u8; M] {
    const { assert!(M == N * 2, "encode_hex_stack requires M == N * 2") };
    let mut out = [0u8; M];
    let mut i = 0;
    while i < N {
        let b = bytes[i];
        out[i * 2] = HEX_ENC[(b >> 4) as usize];
        out[i * 2 + 1] = HEX_ENC[(b & 0x0f) as usize];
        i += 1;
    }
    out
}

/// Encodes `bytes` as lowercase hexadecimal without a `0x` prefix.
#[must_use]
pub fn encode_hex(bytes: &[u8]) -> String {
    let mut out = vec![0u8; bytes.len() * 2];
    for (i, &b) in bytes.iter().enumerate() {
        out[i * 2] = HEX_ENC[(b >> 4) as usize];
        out[i * 2 + 1] = HEX_ENC[(b & 0x0f) as usize];
    }
    // SAFETY-FREE: every byte comes from ASCII `HEX_ENC`.
    String::from_utf8(out).expect("HEX_ENC produces valid ASCII/UTF-8")
}

/// Encodes `bytes` as lowercase hexadecimal prefixed with `"0x"`.
#[must_use]
pub fn encode_hex_prefixed(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(2 + bytes.len() * 2);
    out.extend_from_slice(b"0x");
    for &b in bytes {
        out.push(HEX_ENC[(b >> 4) as usize]);
        out.push(HEX_ENC[(b & 0x0f) as usize]);
    }
    String::from_utf8(out).expect("HEX_ENC produces valid ASCII/UTF-8")
}

/// Decodes a raw hexadecimal string (no `0x` prefix) into bytes.
pub fn decode_hex(s: &str) -> Result<Vec<u8>, HexError> {
    let raw = s.as_bytes();
    if !raw.len().is_multiple_of(2) {
        return Err(HexError::OddLength(raw.len()));
    }
    let mut out = Vec::with_capacity(raw.len() / 2);
    let (pairs, _) = raw.as_chunks::<2>();
    for (pair_idx, chunk) in pairs.iter().enumerate() {
        let hi = HEX_DEC_LUT[chunk[0] as usize];
        if hi == 0xff {
            return Err(HexError::InvalidChar {
                pos: pair_idx * 2,
                byte: chunk[0],
            });
        }
        let lo = HEX_DEC_LUT[chunk[1] as usize];
        if lo == 0xff {
            return Err(HexError::InvalidChar {
                pos: pair_idx * 2 + 1,
                byte: chunk[1],
            });
        }
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

/// Decodes a hexadecimal string with an optional `"0x"` or `"0X"` prefix.
pub fn decode_hex_prefixed(s: &str) -> Result<Vec<u8>, HexError> {
    let stripped = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    decode_hex(stripped)
}

/// Decodes a raw hexadecimal string directly into a fixed-size `[u8; N]` array on the stack.
pub fn decode_hex_exact<const N: usize>(s: &str) -> Result<[u8; N], HexError> {
    let raw = s.as_bytes();
    if !raw.len().is_multiple_of(2) {
        return Err(HexError::OddLength(raw.len()));
    }
    if raw.len() != N * 2 {
        return Err(HexError::InvalidLength {
            expected: N,
            got: raw.len() / 2,
        });
    }
    let mut out = [0u8; N];
    let (pairs, _) = raw.as_chunks::<2>();
    for (i, chunk) in pairs.iter().enumerate() {
        let hi = HEX_DEC_LUT[chunk[0] as usize];
        if hi == 0xff {
            return Err(HexError::InvalidChar {
                pos: i * 2,
                byte: chunk[0],
            });
        }
        let lo = HEX_DEC_LUT[chunk[1] as usize];
        if lo == 0xff {
            return Err(HexError::InvalidChar {
                pos: i * 2 + 1,
                byte: chunk[1],
            });
        }
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_testkit::{check_prop, prop_assert_eq};

    #[test]
    fn hex_edge_cases() {
        assert_eq!(encode_hex(&[]), "");
        assert_eq!(decode_hex(""), Ok(Vec::new()));
        assert_eq!(encode_hex(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
        assert_eq!(decode_hex("000FA5ff"), Ok(vec![0x00, 0x0f, 0xa5, 0xff]));
        assert_eq!(
            encode_hex_stack::<4, 8>(&[0xde, 0xad, 0xbe, 0xef]),
            *b"deadbeef"
        );
        assert_eq!(
            decode_hex_exact::<4>("DEADBEEF"),
            Ok([0xde, 0xad, 0xbe, 0xef])
        );
        assert_eq!(decode_hex("abc"), Err(HexError::OddLength(3)));
        assert_eq!(
            decode_hex("0g"),
            Err(HexError::InvalidChar { pos: 1, byte: b'g' })
        );
        assert_eq!(
            decode_hex_exact::<4>("0011"),
            Err(HexError::InvalidLength {
                expected: 4,
                got: 2
            })
        );
        assert!(is_hex(""));
        assert!(is_hex("0123456789abcdefABCDEF"));
        assert!(!is_hex("0x12"));
        assert!(!is_hex("abc"));
    }

    #[test]
    fn prop_hex_roundtrip() {
        check_prop("prop_hex_encode_decode_roundtrip", |g| {
            let data = g.bytes(0..=128);
            let enc = encode_hex(&data);
            prop_assert_eq!(enc.len(), data.len() * 2);
            prop_assert_eq!(decode_hex(&enc), Ok(data));
            Ok(())
        });
    }
}
