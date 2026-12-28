//! ABI binary unpacking with exact Go parity (including unsigned `int256` decode,
//! strict `read_bool` padding, inline `T[N]` dynamic arrays, and issue #269 aliasing guard).
//!
//! Port of go-zenon-v1 `internal/codec/abi/unpack.go`.

use zenon_common::math::{I512, U256};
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
        (true, 32) => AbiValue::Uint32(u32::from_be_bytes(
            word[len - 4..].try_into().expect("4 bytes"),
        )),
        (true, 64) => AbiValue::Uint64(u64::from_be_bytes(
            word[len - 8..].try_into().expect("8 bytes"),
        )),
        (false, 8) => AbiValue::Int8(word[len - 1] as i8),
        (false, 16) => AbiValue::Int16(u16::from_be_bytes([word[len - 2], word[len - 1]]) as i16),
        (false, 32) => {
            AbiValue::Int32(u32::from_be_bytes(word[len - 4..].try_into().expect("4 bytes")) as i32)
        }
        (false, 64) => {
            AbiValue::Int64(u64::from_be_bytes(word[len - 8..].try_into().expect("8 bytes")) as i64)
        }
        _ => {
            let u = U256::from_be_slice(word).expect("ABI word fits U256");
            AbiValue::BigInt(I512::from_uint(u.widen::<8>()))
        }
    }
}

/// Reads a boolean from a 32-byte word, strictly rejecting any non-zero high byte or value > 1
/// (`vm/abi/unpack.go:readBool`).
pub(crate) fn read_bool(word: &[u8]) -> Result<bool, AbiError> {
    if word[..31].iter().any(|&b| b != 0) {
        return Err(AbiError::BadBool);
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
/// enforcing the issue #269 aliased dynamic-element byte-budget guard.
fn for_each_unpack(
    t: &AbiType,
    output: &[u8],
    start: usize,
    size: usize,
) -> Result<AbiValue, AbiError> {
    let remaining = output.len() - start;
    if size > remaining / WORD_SIZE {
        return Err(AbiError::ArrayTooLong { size, remaining });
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
    let mut items = Vec::with_capacity(size);

    let mut i = start;
    for index in 0..size {
        if dynamic_elems {
            let offset = read_offset_or_len(&output[i..i + WORD_SIZE])?;
            if offset > output.len() - WORD_SIZE {
                return Err(AbiError::ElementOffsetOutOfBounds {
                    index,
                    offset,
                    output_len: output.len(),
                });
            }
            let begin = offset + WORD_SIZE;
            let length = read_offset_or_len(&output[offset..begin])?;
            if length > output.len() - decoded {
                return Err(AbiError::AliasedDynamicElements);
            }
            decoded += length;
            if length > output.len() - begin {
                return Err(AbiError::ElementTooLong {
                    index,
                    len: length,
                    remaining: output.len() - begin,
                });
            }
        }
        items.push(to_abi_value(i, elem_ty, output)?);
        i = i.saturating_add(elem_size);
    }

    Ok(if t.kind == AbiTypeKind::Slice {
        AbiValue::Slice(items)
    } else {
        AbiValue::Array(items)
    })
}

/// Decodes one ABI value of type `t` starting at byte offset `index` inside `output`
/// (`unpackElement`).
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
        let (length, tail) = length_prefixed(index, output)?;
        match t.kind {
            AbiTypeKind::Slice => for_each_unpack(t, tail, 0, length),
            AbiTypeKind::String => {
                let raw = payload("string", length, tail)?;
                match std::str::from_utf8(raw) {
                    Ok(s) => Ok(AbiValue::String(s.to_owned())),
                    Err(_) => Ok(AbiValue::RawString(raw.to_vec())),
                }
            }
            AbiTypeKind::Bytes => Ok(AbiValue::Bytes(payload("bytes", length, tail)?.to_vec())),
            _ => Err(AbiError::UnknownType(t.to_string())),
        }
    } else {
        let word = &output[index..index + WORD_SIZE];
        match t.kind {
            AbiTypeKind::Array => for_each_unpack(t, output, index, t.size),
            AbiTypeKind::Int => Ok(read_integer(false, t.size, word)),
            AbiTypeKind::Uint => Ok(read_integer(true, t.size, word)),
            AbiTypeKind::Bool => Ok(AbiValue::Bool(read_bool(word)?)),
            AbiTypeKind::Address => Ok(AbiValue::Address(
                Address::from_bytes(&word[WORD_SIZE - ADDRESS_SIZE..WORD_SIZE])
                    .expect("exact 20-byte slice"),
            )),
            AbiTypeKind::TokenStandard => Ok(AbiValue::TokenStandard(
                ZenonTokenStandard::from_bytes(
                    &word[WORD_SIZE - ZENON_TOKEN_STANDARD_SIZE..WORD_SIZE],
                )
                .expect("exact 10-byte slice"),
            )),
            AbiTypeKind::FixedBytes => read_fixed_bytes(t, word),
            AbiTypeKind::Hash => Ok(AbiValue::Hash(
                Hash::from_bytes(&word[WORD_SIZE - HASH_SIZE..WORD_SIZE])
                    .expect("exact 32-byte slice"),
            )),
            _ => Err(AbiError::UnknownType(t.to_string())),
        }
    }
}

/// Follows the offset word at `index`: the length it points to, and what comes behind that length.
fn length_prefixed(index: usize, output: &[u8]) -> Result<(usize, &[u8]), AbiError> {
    let offset = read_offset_or_len(&output[index..index + WORD_SIZE])?;
    if offset > output.len() - WORD_SIZE {
        return Err(AbiError::OffsetOutOfBounds {
            offset,
            output_len: output.len(),
        });
    }
    let (prefix, tail) = output[offset..].split_at(WORD_SIZE);
    Ok((read_offset_or_len(prefix)?, tail))
}

fn payload<'a>(kind: &'static str, length: usize, tail: &'a [u8]) -> Result<&'a [u8], AbiError> {
    tail.get(..length).ok_or(AbiError::PayloadTooLong {
        kind,
        len: length,
        remaining: tail.len(),
    })
}

/// The bytes of the `string` or `bytes` value whose offset word is at `index`, not copied. `None`
/// where decoding fails.
pub(crate) fn peek_payload(index: usize, output: &[u8]) -> Option<&[u8]> {
    output.get(index..)?.get(..WORD_SIZE)?;
    let (length, tail) = length_prefixed(index, output).ok()?;
    tail.get(..length)
}

/// Reads a 32-byte offset or length word, which must fit Go's `int` (`readOffsetOrLen`).
fn read_offset_or_len(word: &[u8]) -> Result<usize, AbiError> {
    let (high, low) = word.split_at(WORD_SIZE - 8);
    if high.iter().any(|&b| b != 0) {
        return Err(AbiError::WordOverflowsInt(None));
    }
    let n = u64::from_be_bytes(low.try_into().expect("8 low bytes"));
    if n > i64::MAX as u64 {
        return Err(AbiError::WordOverflowsInt(Some(n)));
    }
    Ok(n as usize)
}
