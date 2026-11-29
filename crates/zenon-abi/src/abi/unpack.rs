//! ABI binary unpacking with exact Go parity (including unsigned `int256` decode,
//! strict `read_bool` padding, inline `T[N]` dynamic arrays, and issue #269 aliasing guard).
//!
//! 1:1 port of Go `vm/abi/unpack.go`.

use num_bigint::{BigInt, Sign};
use num_traits::ToPrimitive;
use zenon_common::types::{
    Address, Hash, ZenonTokenStandard, ADDRESS_SIZE, HASH_SIZE, ZENON_TOKEN_STANDARD_SIZE,
};

use super::error::AbiError;
use super::numbers::WORD_SIZE;
use super::type_def::{AbiType, AbiTypeKind};
use super::value::AbiValue;

/// Reads an integer from a 32-byte word (`vm/abi/unpack.go:readInteger`).
///
/// Preserves Go's exact quirk (`PORTING.md` §2.3):
/// - `uint8..uint64` read the low 1/2/4/8 bytes, ignoring upper padding bytes.
/// - `int8..int64` read and sign-extend the low 1/2/4/8 bytes, ignoring upper padding bytes.
/// - `int`/`uint` widths `> 64` (including `int256`) decode UNSIGNED via `SetBytes(word)`.
pub(crate) fn read_integer(unsigned: bool, size: usize, word: &[u8]) -> AbiValue {
    let len = word.len();
    match (unsigned, size) {
        (true, 8) => AbiValue::Uint8(word[len - 1]),
        (true, 16) => AbiValue::Uint16(u16::from_be_bytes([word[len - 2], word[len - 1]])),
        (true, 32) => {
            let mut b = [0u8; 4];
            b.copy_from_slice(&word[len - 4..]);
            AbiValue::Uint32(u32::from_be_bytes(b))
        }
        (true, 64) => {
            let mut b = [0u8; 8];
            b.copy_from_slice(&word[len - 8..]);
            AbiValue::Uint64(u64::from_be_bytes(b))
        }
        (false, 8) => AbiValue::Int8(word[len - 1] as i8),
        (false, 16) => AbiValue::Int16(u16::from_be_bytes([word[len - 2], word[len - 1]]) as i16),
        (false, 32) => {
            let mut b = [0u8; 4];
            b.copy_from_slice(&word[len - 4..]);
            AbiValue::Int32(u32::from_be_bytes(b) as i32)
        }
        (false, 64) => {
            let mut b = [0u8; 8];
            b.copy_from_slice(&word[len - 8..]);
            AbiValue::Int64(u64::from_be_bytes(b) as i64)
        }
        _ => AbiValue::BigInt(BigInt::from_bytes_be(Sign::Plus, word)),
    }
}

/// Reads a boolean from a 32-byte word, strictly rejecting any non-zero high byte or value > 1
/// (`vm/abi/unpack.go:readBool`).
pub(crate) fn read_bool(word: &[u8]) -> Result<bool, AbiError> {
    for &b in &word[..31] {
        if b != 0 {
            return Err(AbiError::BadBool);
        }
    }
    match word[31] {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(AbiError::BadBool),
    }
}

/// Reads a fixed-size byte array (`bytes1`..`bytes32`) from the left of `word`
/// (`vm/abi/unpack.go:readFixedBytes`).
pub(crate) fn read_fixed_bytes(t: &AbiType, word: &[u8]) -> Result<AbiValue, AbiError> {
    if t.kind != AbiTypeKind::FixedBytes {
        return Err(AbiError::InvalidFixedBytesType);
    }
    if t.size > WORD_SIZE {
        return Err(AbiError::FixedBytesTooWide);
    }
    if t.size > word.len() {
        return Err(AbiError::FixedBytesInputShort);
    }
    Ok(AbiValue::FixedBytes(word[..t.size].to_vec()))
}

/// Unpacks `size` elements of a slice or fixed-size array starting at `start` in `output`,
/// enforcing the issue #269 aliased dynamic-element byte-budget guard
/// (`vm/abi/unpack.go:forEachUnpack`).
fn for_each_unpack(
    t: &AbiType,
    output: &[u8],
    start: usize,
    size: usize,
) -> Result<AbiValue, AbiError> {
    let span = WORD_SIZE.checked_mul(size);
    let end = span.and_then(|s| start.checked_add(s));
    if end.is_none_or(|e| e > output.len()) {
        return Err(AbiError::ArrayOffsetOverflow {
            offset: start.saturating_add(WORD_SIZE.saturating_mul(size)),
            output_len: output.len(),
        });
    }

    if t.kind != AbiTypeKind::Slice && t.kind != AbiTypeKind::Array {
        return Err(AbiError::InvalidArrayType);
    }

    let elem_ty = t.elem.as_deref().ok_or(AbiError::InvalidArrayType)?;
    let elem_size = if t.kind == AbiTypeKind::Array {
        elem_ty.full_elem_size()
    } else {
        WORD_SIZE
    };

    let dynamic_elems = elem_ty.requires_length_prefix();
    let mut decoded = 0usize;
    let mut items = Vec::with_capacity(size.min(output.len() / WORD_SIZE + 1));

    let mut i = start;
    for _ in 0..size {
        if dynamic_elems {
            let (_, length) = length_prefix_points_to(i, output)?;
            if length > output.len() - decoded {
                return Err(AbiError::AliasedDynamicElements {
                    decoded,
                    length,
                    output_len: output.len(),
                });
            }
            decoded += length;
        }
        let item = to_abi_value(i, elem_ty, output)?;
        items.push(item);
        i = i.saturating_add(elem_size);
    }

    if t.kind == AbiTypeKind::Slice {
        Ok(AbiValue::Slice(items))
    } else {
        Ok(AbiValue::Array(items))
    }
}

/// Decodes one ABI value of type `t` starting at byte offset `index` inside `output`
/// (`vm/abi/unpack.go:toGoType`).
pub fn to_abi_value(index: usize, t: &AbiType, output: &[u8]) -> Result<AbiValue, AbiError> {
    if index
        .checked_add(WORD_SIZE)
        .is_none_or(|end| end > output.len())
    {
        return Err(AbiError::InsufficientLength {
            output_len: output.len(),
            require: index.saturating_add(WORD_SIZE),
        });
    }

    if t.requires_length_prefix() {
        let (begin, length) = length_prefix_points_to(index, output)?;
        match t.kind {
            AbiTypeKind::Slice => for_each_unpack(t, &output[begin..], 0, length),
            AbiTypeKind::String => {
                let slice = &output[begin..begin + length];
                match std::str::from_utf8(slice) {
                    Ok(s) => Ok(AbiValue::String(s.to_owned())),
                    Err(_) => Ok(AbiValue::RawString(slice.to_vec())),
                }
            }
            AbiTypeKind::Bytes => Ok(AbiValue::Bytes(output[begin..begin + length].to_vec())),
            _ => Err(AbiError::UnknownType(t.to_string())),
        }
    } else {
        let word = &output[index..index + WORD_SIZE];
        match t.kind {
            AbiTypeKind::Array => for_each_unpack(t, output, index, t.size),
            AbiTypeKind::Int => Ok(read_integer(false, t.size, word)),
            AbiTypeKind::Uint => Ok(read_integer(true, t.size, word)),
            AbiTypeKind::Bool => Ok(AbiValue::Bool(read_bool(word)?)),
            AbiTypeKind::Address => {
                let addr = Address::from_bytes(&word[WORD_SIZE - ADDRESS_SIZE..WORD_SIZE])
                    .expect("exact 20-byte slice");
                Ok(AbiValue::Address(addr))
            }
            AbiTypeKind::TokenStandard => {
                let zts = ZenonTokenStandard::from_bytes(
                    &word[WORD_SIZE - ZENON_TOKEN_STANDARD_SIZE..WORD_SIZE],
                )
                .expect("exact 10-byte slice");
                Ok(AbiValue::TokenStandard(zts))
            }
            AbiTypeKind::FixedBytes => read_fixed_bytes(t, word),
            AbiTypeKind::Hash => {
                let hash = Hash::from_bytes(&word[WORD_SIZE - HASH_SIZE..WORD_SIZE])
                    .expect("exact 32-byte slice");
                Ok(AbiValue::Hash(hash))
            }
            _ => Err(AbiError::UnknownType(t.to_string())),
        }
    }
}

/// Interprets the 32-byte word at `output[index..index + 32]` as a byte offset to a length-prefixed
/// dynamic element and returns `(payload_start, element_length)`
/// (`vm/abi/unpack.go:lengthPrefixPointsTo`).
pub(crate) fn length_prefix_points_to(
    index: usize,
    output: &[u8],
) -> Result<(usize, usize), AbiError> {
    let big_offset = BigInt::from_bytes_be(Sign::Plus, &output[index..index + WORD_SIZE]);
    let big_offset_end = big_offset + BigInt::from(WORD_SIZE);
    let output_len_big = BigInt::from(output.len());

    if big_offset_end > output_len_big {
        return Err(AbiError::BigSliceOffsetOverflow {
            offset_end: big_offset_end,
            output_len: output.len(),
        });
    }
    if big_offset_end.bits() > 63 {
        return Err(AbiError::BigOffsetOverflow(big_offset_end));
    }

    let offset_end = big_offset_end.to_usize().expect("bounded by output.len()");
    let length_big = BigInt::from_bytes_be(Sign::Plus, &output[offset_end - WORD_SIZE..offset_end]);

    let total_size = &big_offset_end + &length_big;
    if total_size.bits() > 63 {
        return Err(AbiError::BigLengthOverflow(total_size));
    }
    if total_size > output_len_big {
        return Err(AbiError::InsufficientBigLength {
            output_len: output.len(),
            require: total_size,
        });
    }

    let length = length_big.to_usize().expect("bounded by output.len()");
    Ok((offset_end, length))
}
