//! Iterative, zero-dependency Protobuf v3 wire-format codec (`protowire`).
//!
//! Replaces `prost` and `prost-build` across the workspace (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §3.3.2,
//! Trap T8). Supports all 6 Protobuf wire types (`Varint=0`, `Fixed64=1`, `Bytes=2`,
//! `StartGroup=3`, `EndGroup=4`, `Fixed32=5`) with iterative heap-stack group skipping capped at
//! [`MAX_GROUP_DEPTH`] (`10_000`) — zero thread-stack recursion.

#![forbid(unsafe_code)]

use std::fmt;

/// Maximum recursive group-nesting budget while skipping unknown fields (Trap T8), matching Go
/// `protowire.DefaultRecursionLimit` (`10_000`). Because Go checks `depth < 0` on entering each
/// nested `StartGroup`, up to `MAX_GROUP_DEPTH + 1` (`10_001`) nested `StartGroup` tags are
/// accepted and `10_002+` are rejected with [`ProtoError::GroupDepthExceeded`].
pub const MAX_GROUP_DEPTH: usize = 10_000;

/// Protobuf binary wire type (3-bit tag suffix).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum WireType {
    /// 0: int32, int64, uint32, uint64, sint32, sint64, bool, enum.
    Varint = 0,
    /// 1: fixed64, sfixed64, double.
    Fixed64 = 1,
    /// 2: string, bytes, embedded messages, packed repeated fields.
    Bytes = 2,
    /// 3: deprecated proto2 start-group marker.
    StartGroup = 3,
    /// 4: deprecated proto2 end-group marker.
    EndGroup = 4,
    /// 5: fixed32, sfixed32, float (required for `ProducerDetailProto.{factual_num,expected_num}`).
    Fixed32 = 5,
}

impl WireType {
    /// Converts a 3-bit wire-type tag value into [`WireType`].
    #[inline]
    pub const fn from_u8(raw: u8) -> Result<Self, ProtoError> {
        match raw {
            0 => Ok(Self::Varint),
            1 => Ok(Self::Fixed64),
            2 => Ok(Self::Bytes),
            3 => Ok(Self::StartGroup),
            4 => Ok(Self::EndGroup),
            5 => Ok(Self::Fixed32),
            other => Err(ProtoError::InvalidWireType(other)),
        }
    }
}

/// Error returned when decoding Protobuf wire bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    /// Input ended before the current varint, fixed field, or length-delimited payload completed.
    Truncated,
    /// Varint exceeded 10 bytes or had bits above bit 63 set (`10th byte > 0x01`).
    VarintOverflow,
    /// Field tag had field number `0` or exceeded `u32::MAX`.
    InvalidTag,
    /// Wire type was `6` or `7`.
    InvalidWireType(u8),
    /// Length-delimited field length exceeded `usize` or remaining input bytes.
    LengthOverflow,
    /// Nested StartGroup depth exceeded [`MAX_GROUP_DEPTH`].
    GroupDepthExceeded,
    /// Encountered an `EndGroup` marker with no matching open `StartGroup`.
    UnexpectedEndGroup,
    /// Input ended before all opened `StartGroup` markers closed.
    UnclosedGroup,
    /// String field contained invalid UTF-8.
    InvalidUtf8,
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("protobuf: unexpected EOF"),
            Self::VarintOverflow => f.write_str("protobuf: varint overflow"),
            Self::InvalidTag => f.write_str("protobuf: invalid field tag"),
            Self::InvalidWireType(w) => write!(f, "protobuf: invalid wire type {w}"),
            Self::LengthOverflow => f.write_str("protobuf: length exceeds buffer"),
            Self::GroupDepthExceeded => f.write_str("protobuf: group nesting depth exceeded"),
            Self::UnexpectedEndGroup => f.write_str("protobuf: unexpected end-group tag"),
            Self::UnclosedGroup => f.write_str("protobuf: unclosed start-group"),
            Self::InvalidUtf8 => f.write_str("protobuf: invalid UTF-8 string field"),
        }
    }
}

impl std::error::Error for ProtoError {}

/// Returns the encoded byte length of `v` as an unsigned base-128 varint (`1..=10`).
#[inline]
#[must_use]
pub const fn varint_len(mut v: u64) -> usize {
    let mut len = 1;
    while v >= 0x80 {
        v >>= 7;
        len += 1;
    }
    len
}

/// Appends `v` encoded as an unsigned LEB128 varint to `out`.
#[inline]
pub fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Decodes an unsigned LEB128 varint (max 10 bytes; 10th byte `> 0x01` rejected as
/// [`ProtoError::VarintOverflow`]).
#[inline]
pub fn decode_varint(src: &mut &[u8]) -> Result<u64, ProtoError> {
    let bytes = *src;
    let mut val = 0u64;
    let limit = bytes.len().min(10);
    for (i, &b) in bytes[..limit].iter().enumerate() {
        if i == 9 && b > 0x01 {
            return Err(ProtoError::VarintOverflow);
        }
        val |= u64::from(b & 0x7f) << (i * 7);
        if b < 0x80 {
            *src = &bytes[i + 1..];
            return Ok(val);
        }
    }
    if bytes.len() >= 10 {
        Err(ProtoError::VarintOverflow)
    } else {
        Err(ProtoError::Truncated)
    }
}

/// Appends a Protobuf field tag `((field_num << 3) | wire_type)` to `out`.
#[inline]
pub fn encode_tag(field_num: u32, wire_type: WireType, out: &mut Vec<u8>) {
    debug_assert!(field_num != 0, "protobuf field number cannot be 0");
    encode_varint(
        (u64::from(field_num) << 3) | u64::from(wire_type as u8),
        out,
    );
}

/// Decodes a Protobuf field tag into `(field_number, WireType)`.
/// Rejects `field_number == 0`, tags `> u32::MAX`, and invalid wire types (`6`/`7`).
#[inline]
pub fn decode_tag(src: &mut &[u8]) -> Result<(u32, WireType), ProtoError> {
    let raw = decode_varint(src)?;
    if raw > u64::from(u32::MAX) {
        return Err(ProtoError::InvalidTag);
    }
    let wire_type = WireType::from_u8((raw & 0x07) as u8)?;
    let field_num = (raw >> 3) as u32;
    if field_num == 0 {
        return Err(ProtoError::InvalidTag);
    }
    Ok((field_num, wire_type))
}

/// Decodes a length-delimited byte slice (`WireType::Bytes`).
#[inline]
pub fn decode_bytes<'a>(src: &mut &'a [u8]) -> Result<&'a [u8], ProtoError> {
    let len_u64 = decode_varint(src)?;
    let len = usize::try_from(len_u64).map_err(|_| ProtoError::LengthOverflow)?;
    if len > src.len() {
        return Err(ProtoError::Truncated);
    }
    let (payload, rest) = src.split_at(len);
    *src = rest;
    Ok(payload)
}

/// Decodes a length-delimited UTF-8 string (`WireType::Bytes`).
#[inline]
pub fn decode_string<'a>(src: &mut &'a [u8]) -> Result<&'a str, ProtoError> {
    let bytes = decode_bytes(src)?;
    std::str::from_utf8(bytes).map_err(|_| ProtoError::InvalidUtf8)
}

/// Decodes a 4-byte little-endian `u32` (`WireType::Fixed32`).
#[inline]
pub fn decode_fixed32(src: &mut &[u8]) -> Result<u32, ProtoError> {
    if src.len() < 4 {
        return Err(ProtoError::Truncated);
    }
    let (head, rest) = src.split_at(4);
    *src = rest;
    Ok(u32::from_le_bytes([head[0], head[1], head[2], head[3]]))
}

/// Decodes an 8-byte little-endian `u64` (`WireType::Fixed64`).
#[inline]
pub fn decode_fixed64(src: &mut &[u8]) -> Result<u64, ProtoError> {
    if src.len() < 8 {
        return Err(ProtoError::Truncated);
    }
    let (head, rest) = src.split_at(8);
    *src = rest;
    Ok(u64::from_le_bytes([
        head[0], head[1], head[2], head[3], head[4], head[5], head[6], head[7],
    ]))
}

/// Proto3 helper: encodes a `uint64` field only when `val != 0`.
#[inline]
pub fn encode_u64_field(field_num: u32, val: u64, out: &mut Vec<u8>) {
    if val != 0 {
        encode_tag(field_num, WireType::Varint, out);
        encode_varint(val, out);
    }
}

/// Encodes a `uint64` field unconditionally (even when `val == 0`).
#[inline]
pub fn encode_u64_field_always(field_num: u32, val: u64, out: &mut Vec<u8>) {
    encode_tag(field_num, WireType::Varint, out);
    encode_varint(val, out);
}

/// Proto3 helper: encodes a `uint32` field only when `val != 0`.
#[inline]
pub fn encode_u32_field(field_num: u32, val: u32, out: &mut Vec<u8>) {
    if val != 0 {
        encode_tag(field_num, WireType::Varint, out);
        encode_varint(u64::from(val), out);
    }
}

/// Proto3 helper: encodes an `int64` field (two's-complement 64-bit varint) only when `val != 0`.
#[inline]
pub fn encode_i64_field(field_num: u32, val: i64, out: &mut Vec<u8>) {
    if val != 0 {
        encode_tag(field_num, WireType::Varint, out);
        encode_varint(val as u64, out);
    }
}

/// Proto3 helper: encodes a `bool` field only when `val == true`.
#[inline]
pub fn encode_bool_field(field_num: u32, val: bool, out: &mut Vec<u8>) {
    if val {
        encode_tag(field_num, WireType::Varint, out);
        out.push(1);
    }
}

/// Proto3 helper: encodes a `fixed32` field only when `val != 0`.
#[inline]
pub fn encode_fixed32_field(field_num: u32, val: u32, out: &mut Vec<u8>) {
    if val != 0 {
        encode_tag(field_num, WireType::Fixed32, out);
        out.extend_from_slice(&val.to_le_bytes());
    }
}

/// Proto3 helper: encodes a `fixed64` field only when `val != 0`.
#[inline]
pub fn encode_fixed64_field(field_num: u32, val: u64, out: &mut Vec<u8>) {
    if val != 0 {
        encode_tag(field_num, WireType::Fixed64, out);
        out.extend_from_slice(&val.to_le_bytes());
    }
}

/// Proto3 helper: encodes a `bytes` field only when `!val.is_empty()`.
#[inline]
pub fn encode_bytes_field(field_num: u32, val: &[u8], out: &mut Vec<u8>) {
    if !val.is_empty() {
        encode_bytes_field_always(field_num, val, out);
    }
}

/// Encodes a length-delimited `bytes` or submessage field unconditionally (even if empty).
#[inline]
pub fn encode_bytes_field_always(field_num: u32, val: &[u8], out: &mut Vec<u8>) {
    encode_tag(field_num, WireType::Bytes, out);
    encode_varint(val.len() as u64, out);
    out.extend_from_slice(val);
}

/// Proto3 helper: encodes a `string` field only when `!val.is_empty()`.
#[inline]
pub fn encode_string_field(field_num: u32, val: &str, out: &mut Vec<u8>) {
    encode_bytes_field(field_num, val.as_bytes(), out);
}

/// Encodes a nested submessage field (length-delimited, unconditionally emitted when present).
#[inline]
pub fn encode_message_field(field_num: u32, encoded_msg: &[u8], out: &mut Vec<u8>) {
    encode_bytes_field_always(field_num, encoded_msg, out);
}

/// Decodes a Protobuf field tag inside a skipped group, matching Go `protowire.ConsumeTag`
/// (`field_number` in `1..=i32::MAX`, i.e., up to `2^31 - 1`, wider than top-level
/// [`decode_tag`] which caps raw tag varints at `u32::MAX`).
#[inline]
fn decode_group_tag(src: &mut &[u8]) -> Result<(u32, WireType), ProtoError> {
    let raw = decode_varint(src)?;
    let field_num = raw >> 3;
    if field_num == 0 || field_num > u64::from(i32::MAX as u32) {
        return Err(ProtoError::InvalidTag);
    }
    let wire_type = WireType::from_u8((raw & 0x07) as u8)?;
    Ok((field_num as u32, wire_type))
}

/// Skips a single field payload iteratively with zero thread-stack recursion.
///
/// For `WireType::StartGroup`, uses an explicit heap `Vec<u32>` stack of open group field numbers
/// matching Go `protowire.ConsumeFieldValue` (`protowire.DefaultRecursionLimit = 10_000`):
/// accepts up to `MAX_GROUP_DEPTH + 1` (`10_001`) nested `StartGroup`s, decodes inner tags with
/// field numbers `1..=i32::MAX` (`protowire.ConsumeTag`), and rejects stray `WireType::EndGroup`,
/// mismatched end-group field numbers, unclosed groups at EOF, and nesting depth `> 10_001`.
pub fn skip_field_iterative(
    wire_type: WireType,
    field_num: u32,
    src: &mut &[u8],
) -> Result<(), ProtoError> {
    match wire_type {
        WireType::Varint => {
            decode_varint(src)?;
            return Ok(());
        }
        WireType::Fixed64 => {
            decode_fixed64(src)?;
            return Ok(());
        }
        WireType::Bytes => {
            decode_bytes(src)?;
            return Ok(());
        }
        WireType::Fixed32 => {
            decode_fixed32(src)?;
            return Ok(());
        }
        WireType::EndGroup => return Err(ProtoError::UnexpectedEndGroup),
        WireType::StartGroup => {}
    }

    let mut group_stack: Vec<u32> = Vec::with_capacity(8);
    group_stack.push(field_num);

    while let Some(&expected_end) = group_stack.last() {
        if src.is_empty() {
            return Err(ProtoError::UnclosedGroup);
        }
        let (inner_field, inner_wt) = decode_group_tag(src)?;
        match inner_wt {
            WireType::Varint => {
                decode_varint(src)?;
            }
            WireType::Fixed64 => {
                decode_fixed64(src)?;
            }
            WireType::Bytes => {
                decode_bytes(src)?;
            }
            WireType::Fixed32 => {
                decode_fixed32(src)?;
            }
            WireType::StartGroup => {
                if group_stack.len() > MAX_GROUP_DEPTH {
                    return Err(ProtoError::GroupDepthExceeded);
                }
                group_stack.push(inner_field);
            }
            WireType::EndGroup => {
                if inner_field != expected_end {
                    return Err(ProtoError::UnexpectedEndGroup);
                }
                group_stack.pop();
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_testkit::{check_prop, prop_assert, prop_assert_eq};

    #[test]
    fn varint_overflow_and_invalid_tags() {
        // Maximum 10-byte varint (u64::MAX): 9x 0xff + 0x01
        let max_bytes = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        let mut slice: &[u8] = &max_bytes;
        assert_eq!(decode_varint(&mut slice), Ok(u64::MAX));
        assert!(slice.is_empty());

        // 10th byte == 0x02 MUST fail as VarintOverflow
        let bad_10th = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02];
        let mut s2: &[u8] = &bad_10th;
        assert_eq!(decode_varint(&mut s2), Err(ProtoError::VarintOverflow));

        // 11-byte varint MUST fail as VarintOverflow
        let bad_11 = [0x80; 11];
        let mut s3: &[u8] = &bad_11;
        assert_eq!(decode_varint(&mut s3), Err(ProtoError::VarintOverflow));

        // Field number 0 rejected
        let mut ztag: &[u8] = &[0x00];
        assert_eq!(decode_tag(&mut ztag), Err(ProtoError::InvalidTag));

        // Wire type 6 & 7 rejected
        let mut wt6: &[u8] = &[(1 << 3) | 6];
        assert_eq!(decode_tag(&mut wt6), Err(ProtoError::InvalidWireType(6)));

        // Top-level decode_tag accepts max u32 tag (field_num = 2^29 - 1, wire_type = Fixed32)
        // and rejects any raw tag > u32::MAX (e.g. 2^32 = 0x80 0x80 0x80 0x80 0x10).
        let mut max_valid_buf = Vec::new();
        encode_varint(((1u64 << 29) - 1) << 3 | 5, &mut max_valid_buf);
        let mut s_max: &[u8] = &max_valid_buf;
        assert_eq!(
            decode_tag(&mut s_max),
            Ok(((1u32 << 29) - 1, WireType::Fixed32))
        );
        assert!(s_max.is_empty());

        let mut u32_max_buf = Vec::new();
        encode_varint(u64::from(u32::MAX), &mut u32_max_buf);
        let mut s_u32_max: &[u8] = &u32_max_buf;
        assert_eq!(
            decode_tag(&mut s_u32_max),
            Err(ProtoError::InvalidWireType(7))
        );

        let over_u32_tag = [0x80u8, 0x80, 0x80, 0x80, 0x10]; // varint 2^32 > u32::MAX
        let mut s_over: &[u8] = &over_u32_tag;
        assert_eq!(decode_tag(&mut s_over), Err(ProtoError::InvalidTag));

        let mut huge_tag_buf = Vec::new();
        encode_varint(u64::from(u32::MAX) << 3, &mut huge_tag_buf);
        let mut s_huge: &[u8] = &huge_tag_buf;
        assert_eq!(decode_tag(&mut s_huge), Err(ProtoError::InvalidTag));
    }

    #[test]
    fn iterative_group_skip_at_max_depth_and_wide_inner_tags() {
        // Go protowire.ConsumeFieldValue allows up to MAX_GROUP_DEPTH + 1 (10_001) nested
        // StartGroups iteratively without overflowing the call stack!
        let max_accepted = MAX_GROUP_DEPTH + 1;
        let mut ok_buf = Vec::with_capacity(max_accepted * 2);
        for _ in 0..max_accepted {
            encode_tag(1, WireType::StartGroup, &mut ok_buf);
        }
        for _ in 0..max_accepted {
            encode_tag(1, WireType::EndGroup, &mut ok_buf);
        }
        let mut s: &[u8] = &ok_buf;
        let (fnum, wt) = decode_tag(&mut s).unwrap();
        assert_eq!(skip_field_iterative(wt, fnum, &mut s), Ok(()));
        assert!(s.is_empty());

        // Depth == MAX_GROUP_DEPTH + 2 (10_002) MUST fail with GroupDepthExceeded.
        let rejected = MAX_GROUP_DEPTH + 2;
        let mut deep_buf = Vec::with_capacity(rejected * 2);
        for _ in 0..rejected {
            encode_tag(1, WireType::StartGroup, &mut deep_buf);
        }
        for _ in 0..rejected {
            encode_tag(1, WireType::EndGroup, &mut deep_buf);
        }
        let mut s2: &[u8] = &deep_buf;
        let (fnum2, wt2) = decode_tag(&mut s2).unwrap();
        assert_eq!(
            skip_field_iterative(wt2, fnum2, &mut s2),
            Err(ProtoError::GroupDepthExceeded)
        );

        // Inside skipped groups, Go protowire.ConsumeTag accepts field numbers up to i32::MAX
        // (2^31 - 1). Hex `0b 80 80 80 80 10 05 0c`: StartGroup(1), inner varint tag 2^32
        // (field_num = 2^29, wire_type = Varint) = 5, EndGroup(1). All 7 inner bytes consumed!
        let wide_inner_group = [0x0bu8, 0x80, 0x80, 0x80, 0x80, 0x10, 0x05, 0x0c];
        let mut s3: &[u8] = &wide_inner_group;
        let (fnum3, wt3) = decode_tag(&mut s3).unwrap();
        assert_eq!((fnum3, wt3), (1, WireType::StartGroup));
        assert_eq!(s3.len(), 7);
        assert_eq!(skip_field_iterative(wt3, fnum3, &mut s3), Ok(()));
        assert!(s3.is_empty());

        // Max i32::MAX inner field number accepted; i32::MAX + 1 rejected.
        let mut i32_max_group = Vec::new();
        encode_tag(1, WireType::StartGroup, &mut i32_max_group);
        encode_varint(u64::from(i32::MAX as u32) << 3, &mut i32_max_group);
        encode_varint(42, &mut i32_max_group);
        encode_tag(1, WireType::EndGroup, &mut i32_max_group);
        let mut s4: &[u8] = &i32_max_group;
        let (f4, w4) = decode_tag(&mut s4).unwrap();
        assert_eq!(skip_field_iterative(w4, f4, &mut s4), Ok(()));
        assert!(s4.is_empty());

        let mut i32_over_group = Vec::new();
        encode_tag(1, WireType::StartGroup, &mut i32_over_group);
        encode_varint((i32::MAX as u64 + 1) << 3, &mut i32_over_group);
        encode_varint(42, &mut i32_over_group);
        encode_tag(1, WireType::EndGroup, &mut i32_over_group);
        let mut s5: &[u8] = &i32_over_group;
        let (f5, w5) = decode_tag(&mut s5).unwrap();
        assert_eq!(
            skip_field_iterative(w5, f5, &mut s5),
            Err(ProtoError::InvalidTag)
        );
    }

    #[test]
    fn prop_protowire_varint_and_fields_roundtrip() {
        check_prop("prop_protowire_roundtrip", |g| {
            let v = g.boundary_u64();
            let f32_val = g.boundary_u32();
            let f64_val = g.boundary_u64();
            let payload = g.bytes(0..=64);

            let mut buf = Vec::new();
            encode_varint(v, &mut buf);
            prop_assert_eq!(buf.len(), varint_len(v));
            let mut s: &[u8] = &buf;
            prop_assert_eq!(decode_varint(&mut s), Ok(v));
            prop_assert!(s.is_empty());

            // Multi-field message roundtrip
            buf.clear();
            encode_u64_field_always(1, v, &mut buf);
            encode_bytes_field_always(2, &payload, &mut buf);
            encode_tag(3, WireType::Fixed32, &mut buf);
            buf.extend_from_slice(&f32_val.to_le_bytes());
            encode_tag(4, WireType::Fixed64, &mut buf);
            buf.extend_from_slice(&f64_val.to_le_bytes());

            let mut cur: &[u8] = &buf;
            prop_assert_eq!(decode_tag(&mut cur), Ok((1, WireType::Varint)));
            prop_assert_eq!(decode_varint(&mut cur), Ok(v));
            prop_assert_eq!(decode_tag(&mut cur), Ok((2, WireType::Bytes)));
            prop_assert_eq!(decode_bytes(&mut cur), Ok(payload.as_slice()));
            prop_assert_eq!(decode_tag(&mut cur), Ok((3, WireType::Fixed32)));
            prop_assert_eq!(decode_fixed32(&mut cur), Ok(f32_val));
            prop_assert_eq!(decode_tag(&mut cur), Ok((4, WireType::Fixed64)));
            prop_assert_eq!(decode_fixed64(&mut cur), Ok(f64_val));
            prop_assert!(cur.is_empty());
            Ok(())
        });
    }
}
