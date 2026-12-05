//! Canonical iterative RLP (Recursive Length Prefix) encoder and decoder in `L0`.
//!
//! Replaces `alloy-rlp` and `alloy-rlp-derive` across `zenon-common`, `zenon-nom`, and `zenon-p2p`
//! (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §3.3.3, Trap T8). Enforces strict Ethereum/Go RLP
//! canonicality rules and iterative heap-stack traversal capped at [`MAX_RLP_DEPTH`] (`10_000`)
//! and [`MAX_RLP_FRAME`] (`10 MiB`).

#![forbid(unsafe_code)]

use std::fmt;

use crate::math::{WireInt, U256};

/// Maximum RLP list nesting depth allowed during iterative validation/skipping (Trap T8).
pub const MAX_RLP_DEPTH: usize = 10_000;

/// Maximum RLP frame size enforced by [`validate_rlp_frame`] (`10 MiB`).
pub const MAX_RLP_FRAME: usize = 10 * 1024 * 1024;

/// Decoded RLP item header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// `true` for an RLP list (`0xc0..=0xff`), `false` for a byte string (`0x00..=0xbf`).
    pub list: bool,
    /// Byte length of the payload immediately following this header.
    pub payload_len: usize,
}

/// Error returned by canonical RLP encoding/decoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RlpError {
    /// Input truncated before the declared header or payload length.
    UnexpectedEof,
    /// Extra unconsumed bytes remained after decoding a complete frame.
    TrailingBytes,
    /// Single byte `< 0x80` was encoded with a `0x81` prefix instead of directly.
    NonCanonicalSingleByte,
    /// Long string/list length had a leading zero byte or encoded length `< 56`.
    NonCanonicalLength,
    /// Unsigned integer RLP scalar had a leading `0x00` byte (e.g. `0` encoded as `0x00` instead of `0x80`).
    LeadingZeroInteger,
    /// Attempted to RLP-encode a negative [`WireInt`].
    NegativeInteger,
    /// Expected an RLP byte string, found an RLP list.
    ExpectedString,
    /// Expected an RLP list, found an RLP byte string.
    ExpectedList,
    /// RLP scalar exceeded the target integer bit width.
    IntegerOverflow,
    /// Fixed-length byte array did not match expected byte length.
    InvalidLength { expected: usize, got: usize },
    /// RLP list nesting exceeded [`MAX_RLP_DEPTH`].
    DepthExceeded,
    /// RLP frame exceeded [`MAX_RLP_FRAME`].
    FrameTooLarge(usize),
}

impl fmt::Display for RlpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("rlp: unexpected EOF"),
            Self::TrailingBytes => f.write_str("rlp: trailing bytes after item"),
            Self::NonCanonicalSingleByte => f.write_str("rlp: non-canonical single byte < 0x80"),
            Self::NonCanonicalLength => f.write_str("rlp: non-canonical length prefix"),
            Self::LeadingZeroInteger => f.write_str("rlp: non-canonical leading zero in integer"),
            Self::NegativeInteger => f.write_str("rlp: negative integer cannot be encoded"),
            Self::ExpectedString => f.write_str("rlp: expected byte string, got list"),
            Self::ExpectedList => f.write_str("rlp: expected list, got byte string"),
            Self::IntegerOverflow => f.write_str("rlp: integer exceeds target width"),
            Self::InvalidLength { expected, got } => {
                write!(f, "rlp: expected {expected} bytes, got {got}")
            }
            Self::DepthExceeded => f.write_str("rlp: nesting depth exceeded"),
            Self::FrameTooLarge(n) => write!(f, "rlp: frame size {n} exceeds limit"),
        }
    }
}

impl std::error::Error for RlpError {}

/// Number of big-endian bytes required to encode `len` (`>= 1` for `len > 0`).
#[inline]
#[must_use]
pub const fn length_of_length(len: usize) -> usize {
    if len == 0 {
        0
    } else {
        (usize::BITS - len.leading_zeros()).div_ceil(8) as usize
    }
}

/// Returns the encoded byte length of an RLP list header for `payload_len` bytes.
#[inline]
#[must_use]
pub const fn list_header_len(payload_len: usize) -> usize {
    if payload_len < 56 {
        1
    } else {
        1 + length_of_length(payload_len)
    }
}

/// Returns the total encoded RLP byte length of a byte string `bytes`.
#[inline]
#[must_use]
pub const fn bytes_encoded_len(bytes: &[u8]) -> usize {
    match bytes.len() {
        0 => 1,
        1 if bytes[0] < 0x80 => 1,
        n if n < 56 => 1 + n,
        n => 1 + length_of_length(n) + n,
    }
}

/// Encodes an RLP string or list header (`0x80`/`0xb7` or `0xc0`/`0xf7` base).
#[inline]
pub fn encode_header(list: bool, payload_len: usize, out: &mut Vec<u8>) {
    let short_base = if list { 0xc0u8 } else { 0x80u8 };
    let long_base = if list { 0xf7u8 } else { 0xb7u8 };
    if payload_len < 56 {
        out.push(short_base + (payload_len as u8));
    } else {
        let len_bytes = (payload_len as u64).to_be_bytes();
        let first_nz = len_bytes
            .iter()
            .position(|&b| b != 0)
            .unwrap_or(len_bytes.len());
        let sig = &len_bytes[first_nz..];
        out.push(long_base + (sig.len() as u8));
        out.extend_from_slice(sig);
    }
}

/// Appends an RLP list header for `payload_len` bytes.
#[inline]
pub fn encode_list_header(payload_len: usize, out: &mut Vec<u8>) {
    encode_header(true, payload_len, out);
}

/// Appends an RLP-encoded byte string.
#[inline]
pub fn encode_bytes(bytes: &[u8], out: &mut Vec<u8>) {
    if bytes.len() == 1 && bytes[0] < 0x80 {
        out.push(bytes[0]);
    } else {
        encode_header(false, bytes.len(), out);
        out.extend_from_slice(bytes);
    }
}

/// Appends a canonical RLP-encoded unsigned 64-bit integer (`0 -> 0x80`, minimal big-endian).
#[inline]
pub fn encode_u64(v: u64, out: &mut Vec<u8>) {
    if v == 0 {
        out.push(0x80);
        return;
    }
    if v < 0x80 {
        out.push(v as u8);
        return;
    }
    let be = v.to_be_bytes();
    let first_nz = be.iter().position(|&b| b != 0).unwrap_or(8);
    encode_bytes(&be[first_nz..], out);
}

/// Appends a canonical RLP-encoded [`U256`] (`0 -> 0x80`, minimal big-endian).
#[inline]
pub fn encode_u256(v: &U256, out: &mut Vec<u8>) {
    let mut scratch = [0u8; 32];
    let min = v.to_minimal_be(&mut scratch);
    encode_bytes(min, out);
}

/// Appends a canonical RLP-encoded [`WireInt`], rejecting negative values (`RlpError::NegativeInteger`).
pub fn encode_wire_int(v: &WireInt, out: &mut Vec<u8>) -> Result<(), RlpError> {
    if v.is_negative() {
        return Err(RlpError::NegativeInteger);
    }
    match v {
        WireInt::Inline { mag, .. } => {
            encode_u256(mag, out);
        }
        WireInt::Oversized { mag_be, .. } => {
            encode_bytes(mag_be, out);
        }
    }
    Ok(())
}

/// Decodes a canonical RLP item header and advances `src` to the start of the item's payload.
///
/// For single-byte strings (`0x00..=0x7f`), returns `Header { list: false, payload_len: 1 }`
/// and leaves `src` pointing AT that single byte so callers uniformly slice `&src[..header.payload_len]`.
#[inline]
pub fn decode_header(src: &mut &[u8]) -> Result<Header, RlpError> {
    let bytes = *src;
    let &b = bytes.first().ok_or(RlpError::UnexpectedEof)?;
    match b {
        0x00..=0x7f => Ok(Header {
            list: false,
            payload_len: 1,
        }),
        0x80..=0xb7 => {
            let len = (b - 0x80) as usize;
            let rest = &bytes[1..];
            if rest.len() < len {
                return Err(RlpError::UnexpectedEof);
            }
            if len == 1 && rest[0] < 0x80 {
                return Err(RlpError::NonCanonicalSingleByte);
            }
            *src = rest;
            Ok(Header {
                list: false,
                payload_len: len,
            })
        }
        0xb8..=0xbf => {
            let len_of_len = (b - 0xb7) as usize;
            let len = decode_long_len(&bytes[1..], len_of_len)?;
            let rest = &bytes[1 + len_of_len..];
            if rest.len() < len {
                return Err(RlpError::UnexpectedEof);
            }
            *src = rest;
            Ok(Header {
                list: false,
                payload_len: len,
            })
        }
        0xc0..=0xf7 => {
            let len = (b - 0xc0) as usize;
            let rest = &bytes[1..];
            if rest.len() < len {
                return Err(RlpError::UnexpectedEof);
            }
            *src = rest;
            Ok(Header {
                list: true,
                payload_len: len,
            })
        }
        0xf8..=0xff => {
            let len_of_len = (b - 0xf7) as usize;
            let len = decode_long_len(&bytes[1..], len_of_len)?;
            let rest = &bytes[1 + len_of_len..];
            if rest.len() < len {
                return Err(RlpError::UnexpectedEof);
            }
            *src = rest;
            Ok(Header {
                list: true,
                payload_len: len,
            })
        }
    }
}

#[inline]
fn decode_long_len(bytes: &[u8], len_of_len: usize) -> Result<usize, RlpError> {
    if bytes.len() < len_of_len {
        return Err(RlpError::UnexpectedEof);
    }
    if bytes[0] == 0 {
        return Err(RlpError::NonCanonicalLength);
    }
    if len_of_len > std::mem::size_of::<usize>() {
        return Err(RlpError::UnexpectedEof);
    }
    let mut len = 0usize;
    for &b in &bytes[..len_of_len] {
        len = (len << 8) | usize::from(b);
    }
    if len < 56 {
        return Err(RlpError::NonCanonicalLength);
    }
    Ok(len)
}

/// Decodes an RLP byte string and advances `src` past it.
#[inline]
pub fn decode_bytes<'a>(src: &mut &'a [u8]) -> Result<&'a [u8], RlpError> {
    let header = decode_header(src)?;
    if header.list {
        return Err(RlpError::ExpectedString);
    }
    let (payload, rest) = src.split_at(header.payload_len);
    *src = rest;
    Ok(payload)
}

/// Decodes a fixed-size byte array `[u8; N]` from an RLP string.
#[inline]
pub fn decode_fixed_bytes<const N: usize>(src: &mut &[u8]) -> Result<[u8; N], RlpError> {
    let bytes = decode_bytes(src)?;
    if bytes.len() != N {
        return Err(RlpError::InvalidLength {
            expected: N,
            got: bytes.len(),
        });
    }
    let mut out = [0u8; N];
    out.copy_from_slice(bytes);
    Ok(out)
}

/// Decodes a canonical RLP unsigned 64-bit integer, rejecting leading zero bytes.
#[inline]
pub fn decode_u64(src: &mut &[u8]) -> Result<u64, RlpError> {
    let bytes = decode_bytes(src)?;
    if bytes.is_empty() {
        return Ok(0);
    }
    if bytes[0] == 0 {
        return Err(RlpError::LeadingZeroInteger);
    }
    if bytes.len() > 8 {
        return Err(RlpError::IntegerOverflow);
    }
    let mut val = 0u64;
    for &b in bytes {
        val = (val << 8) | u64::from(b);
    }
    Ok(val)
}

/// Decodes a canonical RLP [`U256`], rejecting leading zero bytes and values `>= 2^256`.
#[inline]
pub fn decode_u256(src: &mut &[u8]) -> Result<U256, RlpError> {
    let bytes = decode_bytes(src)?;
    if bytes.is_empty() {
        return Ok(U256::ZERO);
    }
    if bytes[0] == 0 {
        return Err(RlpError::LeadingZeroInteger);
    }
    U256::from_be_slice(bytes).ok_or(RlpError::IntegerOverflow)
}

/// Decodes a canonical unsigned RLP [`WireInt`] (rejects leading zero bytes; accepts `>= 2^256`
/// into `WireInt::Oversized`).
#[inline]
pub fn decode_wire_int(src: &mut &[u8]) -> Result<WireInt, RlpError> {
    let bytes = decode_bytes(src)?;
    if bytes.is_empty() {
        return Ok(WireInt::ZERO);
    }
    if bytes[0] == 0 {
        return Err(RlpError::LeadingZeroInteger);
    }
    Ok(WireInt::from_be_unsigned(bytes))
}

/// Decodes an RLP list header and returns the list's payload slice, advancing `src` past the list.
#[inline]
pub fn decode_list_payload<'a>(src: &mut &'a [u8]) -> Result<&'a [u8], RlpError> {
    let header = decode_header(src)?;
    if !header.list {
        return Err(RlpError::ExpectedList);
    }
    let (payload, rest) = src.split_at(header.payload_len);
    *src = rest;
    Ok(payload)
}

/// Iteratively validates and skips one complete RLP item (string or arbitrarily nested list)
/// with zero thread-stack recursion, enforcing [`MAX_RLP_DEPTH`] (`10_000`).
pub fn skip_item_iterative(src: &mut &[u8]) -> Result<(), RlpError> {
    let header = decode_header(src)?;
    if !header.list {
        *src = &src[header.payload_len..];
        return Ok(());
    }
    let (mut cur, after_root) = src.split_at(header.payload_len);
    let mut stack: Vec<&[u8]> = Vec::with_capacity(8);

    loop {
        if cur.is_empty() {
            match stack.pop() {
                Some(parent_rest) => {
                    cur = parent_rest;
                    continue;
                }
                None => {
                    *src = after_root;
                    return Ok(());
                }
            }
        }
        let inner = decode_header(&mut cur)?;
        if inner.list {
            if stack.len() + 1 >= MAX_RLP_DEPTH {
                return Err(RlpError::DepthExceeded);
            }
            let (child_payload, parent_rest) = cur.split_at(inner.payload_len);
            stack.push(parent_rest);
            cur = child_payload;
        } else {
            cur = &cur[inner.payload_len..];
        }
    }
}

/// Validates a complete RLP frame: enforces `data.len() <= MAX_RLP_FRAME`, full iterative
/// canonicality + depth `<= MAX_RLP_DEPTH`, and zero trailing bytes.
pub fn validate_rlp_frame(data: &[u8]) -> Result<(), RlpError> {
    if data.len() > MAX_RLP_FRAME {
        return Err(RlpError::FrameTooLarge(data.len()));
    }
    let mut slice = data;
    skip_item_iterative(&mut slice)?;
    if !slice.is_empty() {
        return Err(RlpError::TrailingBytes);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_testkit::{check_prop, prop_assert_eq};

    #[test]
    fn canonicality_rejections_and_scalars() {
        // Non-canonical single byte < 0x80 encoded with 0x81 prefix
        for b in 0x00u8..0x80 {
            let raw = [0x81, b];
            let mut s: &[u8] = &raw;
            assert_eq!(decode_bytes(&mut s), Err(RlpError::NonCanonicalSingleByte));
        }
        // 0x81 0x80 IS canonical (1-byte string [0x80])
        let mut ok_80: &[u8] = &[0x81, 0x80];
        assert_eq!(decode_bytes(&mut ok_80), Ok(&[0x80u8][..]));

        // Non-canonical long string length (< 56 or leading zero)
        let mut bad_short_long = vec![0xb8, 55];
        bad_short_long.extend_from_slice(&[0xaa; 55]);
        assert_eq!(
            validate_rlp_frame(&bad_short_long),
            Err(RlpError::NonCanonicalLength)
        );
        let mut bad_lead_zero = vec![0xb9, 0x00, 56];
        bad_lead_zero.extend_from_slice(&[0xaa; 56]);
        assert_eq!(
            validate_rlp_frame(&bad_lead_zero),
            Err(RlpError::NonCanonicalLength)
        );

        // Non-canonical long list length
        let mut bad_list_len = vec![0xf8, 55];
        bad_list_len.extend_from_slice(&[0x01; 55]);
        assert_eq!(
            validate_rlp_frame(&bad_list_len),
            Err(RlpError::NonCanonicalLength)
        );

        // Leading zero in integers rejected (`0x00` for u64/U256/WireInt -> LeadingZeroInteger)
        let mut z_bad: &[u8] = &[0x00];
        assert_eq!(decode_u64(&mut z_bad), Err(RlpError::LeadingZeroInteger));
        let mut z_bad2: &[u8] = &[0x82, 0x00, 0x01];
        assert_eq!(decode_u256(&mut z_bad2), Err(RlpError::LeadingZeroInteger));

        // 0 encodes as 0x80
        let mut buf = Vec::new();
        encode_u64(0, &mut buf);
        assert_eq!(buf, vec![0x80]);
        let mut z_ok: &[u8] = &buf;
        assert_eq!(decode_u64(&mut z_ok), Ok(0));

        // Negative WireInt rejected on encode
        let mut out = Vec::new();
        assert_eq!(
            encode_wire_int(&WireInt::from_i64(-1), &mut out),
            Err(RlpError::NegativeInteger)
        );
    }

    #[test]
    fn iterative_deep_rlp_nesting_depth_10000() {
        // Build nested list of exact depth MAX_RLP_DEPTH (10_000 nested `[...[[]]]`).
        let mut payload = Vec::new();
        for _ in 0..MAX_RLP_DEPTH {
            let mut next = Vec::with_capacity(list_header_len(payload.len()) + payload.len());
            encode_list_header(payload.len(), &mut next);
            next.extend_from_slice(&payload);
            payload = next;
        }
        assert_eq!(validate_rlp_frame(&payload), Ok(()));

        // One more level -> DepthExceeded!
        let mut too_deep = Vec::with_capacity(list_header_len(payload.len()) + payload.len());
        encode_list_header(payload.len(), &mut too_deep);
        too_deep.extend_from_slice(&payload);
        assert_eq!(validate_rlp_frame(&too_deep), Err(RlpError::DepthExceeded));
    }

    #[test]
    fn prop_rlp_bytes_u64_u256_roundtrip() {
        check_prop("prop_rlp_roundtrip", |g| {
            let bytes = g.bytes(0..=128);
            let n = g.boundary_u64();
            let u = U256::from_limbs([g.u64(), g.u64(), g.u64(), g.u64()]);

            let mut item_buf = Vec::new();
            encode_bytes(&bytes, &mut item_buf);
            prop_assert_eq!(item_buf.len(), bytes_encoded_len(&bytes));
            encode_u64(n, &mut item_buf);
            encode_u256(&u, &mut item_buf);

            let mut frame = Vec::new();
            encode_list_header(item_buf.len(), &mut frame);
            frame.extend_from_slice(&item_buf);

            prop_assert_eq!(validate_rlp_frame(&frame), Ok(()));
            let mut s: &[u8] = &frame;
            let mut payload = decode_list_payload(&mut s).map_err(|e| e.to_string())?;
            prop_assert_eq!(s.len(), 0);
            prop_assert_eq!(decode_bytes(&mut payload), Ok(bytes.as_slice()));
            prop_assert_eq!(decode_u64(&mut payload), Ok(n));
            prop_assert_eq!(decode_u256(&mut payload), Ok(u));
            prop_assert_eq!(payload.len(), 0);
            Ok(())
        });
    }
}
