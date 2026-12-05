//! ABI value type-checking and packing.
//!
//! 1:1 port of Go `vm/abi/pack.go`, `vm/abi/error.go:typeCheck`, and `vm/abi/type.go:pack`.

use zenon_common::math::I512;

use super::error::AbiError;
use super::numbers::{left_pad_bytes, right_pad_bytes, u256, WORD_SIZE};
use super::type_def::{AbiType, AbiTypeKind};
use super::value::AbiValue;

/// Packs `[length_word || right_padded_bytes]` matching Go `packBytesSlice`.
pub(crate) fn pack_bytes_slice(bytes: &[u8], len: usize) -> Vec<u8> {
    let length_word = u256(I512::from_u64(len as u64));
    let padded_len = len.div_ceil(WORD_SIZE) * WORD_SIZE;
    let body = right_pad_bytes(bytes, padded_len);
    let mut out = Vec::with_capacity(WORD_SIZE + body.len());
    out.extend_from_slice(&length_word);
    out.extend_from_slice(&body);
    out
}

fn as_byte_sequence(val: &AbiValue) -> Option<&[u8]> {
    match val {
        AbiValue::Address(a) => Some(a.as_bytes()),
        AbiValue::TokenStandard(z) => Some(z.as_bytes()),
        AbiValue::Hash(h) => Some(h.as_bytes()),
        AbiValue::Bytes(b) | AbiValue::FixedBytes(b) => Some(b.as_slice()),
        _ => None,
    }
}

fn type_mismatch(t: &AbiType, val: &AbiValue) -> AbiError {
    AbiError::TypeMismatch {
        expected: t.to_string(),
        got: val.type_name(),
    }
}

/// Checks that `val` is assignable to `t`, enforcing exact fixed-width sizes and recursive
/// slice/array element shapes (`vm/abi/error.go:typeCheck` & `sliceTypeCheck`).
pub fn type_check(t: &AbiType, val: &AbiValue) -> Result<(), AbiError> {
    match t.kind {
        AbiTypeKind::Slice | AbiTypeKind::Array => {
            let (AbiValue::Slice(items) | AbiValue::Array(items)) = val else {
                return Err(type_mismatch(t, val));
            };
            if t.kind == AbiTypeKind::Array && items.len() != t.size {
                return Err(AbiError::TypeMismatch {
                    expected: t.to_string(),
                    got: format!("[{}]", items.len()),
                });
            }
            let elem_ty = t.elem.as_deref().ok_or(AbiError::InvalidArrayType)?;
            for item in items {
                type_check(elem_ty, item)?;
            }
            Ok(())
        }
        AbiTypeKind::Address
        | AbiTypeKind::TokenStandard
        | AbiTypeKind::Hash
        | AbiTypeKind::FixedBytes => {
            if t.kind == AbiTypeKind::FixedBytes && t.size > WORD_SIZE {
                return Err(AbiError::FixedBytesTooWide);
            }
            let Some(bytes) = as_byte_sequence(val) else {
                return Err(type_mismatch(t, val));
            };
            if bytes.len() != t.size {
                return Err(type_mismatch(t, val));
            }
            Ok(())
        }
        AbiTypeKind::Int => {
            let ok = match t.size {
                8 => matches!(val, AbiValue::Int8(_)),
                16 => matches!(val, AbiValue::Int16(_)),
                32 => matches!(val, AbiValue::Int32(_)),
                64 => matches!(val, AbiValue::Int64(_)),
                _ => matches!(val, AbiValue::BigInt(_)),
            };
            if ok {
                Ok(())
            } else {
                Err(type_mismatch(t, val))
            }
        }
        AbiTypeKind::Uint => {
            let ok = match t.size {
                8 => matches!(val, AbiValue::Uint8(_)),
                16 => matches!(val, AbiValue::Uint16(_)),
                32 => matches!(val, AbiValue::Uint32(_)),
                64 => matches!(val, AbiValue::Uint64(_)),
                _ => matches!(val, AbiValue::BigInt(_)),
            };
            if ok {
                Ok(())
            } else {
                Err(type_mismatch(t, val))
            }
        }
        AbiTypeKind::Bool => matches!(val, AbiValue::Bool(_))
            .then_some(())
            .ok_or_else(|| type_mismatch(t, val)),
        AbiTypeKind::String => matches!(val, AbiValue::String(_) | AbiValue::RawString(_))
            .then_some(())
            .ok_or_else(|| type_mismatch(t, val)),
        AbiTypeKind::Bytes => matches!(val, AbiValue::Bytes(_))
            .then_some(())
            .ok_or_else(|| type_mismatch(t, val)),
    }
}

/// Packs an elementary ABI value (`vm/abi/pack.go:packElement`).
pub(crate) fn pack_element(t: &AbiType, val: &AbiValue) -> Result<Vec<u8>, AbiError> {
    match t.kind {
        AbiTypeKind::Int | AbiTypeKind::Uint => pack_num(val),
        AbiTypeKind::String => match val {
            AbiValue::String(s) => Ok(pack_bytes_slice(s.as_bytes(), s.len())),
            AbiValue::RawString(b) => Ok(pack_bytes_slice(b, b.len())),
            _ => Err(AbiError::PackFailed),
        },
        AbiTypeKind::Address | AbiTypeKind::TokenStandard | AbiTypeKind::Hash => {
            let bytes = as_byte_sequence(val).ok_or(AbiError::PackFailed)?;
            Ok(left_pad_bytes(bytes, WORD_SIZE))
        }
        AbiTypeKind::Bool => match val {
            AbiValue::Bool(true) => Ok(u256(I512::ONE).to_vec()),
            AbiValue::Bool(false) => Ok(vec![0u8; WORD_SIZE]),
            _ => Err(AbiError::PackFailed),
        },
        AbiTypeKind::Bytes => match val {
            AbiValue::Bytes(bytes) => Ok(pack_bytes_slice(bytes, bytes.len())),
            _ => Err(AbiError::PackFailed),
        },
        AbiTypeKind::FixedBytes => {
            let bytes = as_byte_sequence(val).ok_or(AbiError::PackFailed)?;
            Ok(right_pad_bytes(bytes, WORD_SIZE))
        }
        AbiTypeKind::Slice | AbiTypeKind::Array => Err(AbiError::PackFailed),
    }
}

/// Packs an integer value into a 32-byte ABI word (`vm/abi/pack.go:packNum`).
pub(crate) fn pack_num(val: &AbiValue) -> Result<Vec<u8>, AbiError> {
    let n = match *val {
        AbiValue::Uint8(n) => I512::from_u64(u64::from(n)),
        AbiValue::Uint16(n) => I512::from_u64(u64::from(n)),
        AbiValue::Uint32(n) => I512::from_u64(u64::from(n)),
        AbiValue::Uint64(n) => I512::from_u64(n),
        AbiValue::Int8(n) => I512::from_i64(i64::from(n)),
        AbiValue::Int16(n) => I512::from_i64(i64::from(n)),
        AbiValue::Int32(n) => I512::from_i64(i64::from(n)),
        AbiValue::Int64(n) => I512::from_i64(n),
        AbiValue::BigInt(n) => n,
        _ => return Err(AbiError::PackFailed),
    };
    Ok(u256(n).to_vec())
}

/// Packs `val` according to `t`, preserving Go's inline `T[N]` encoding for arrays of dynamic
/// elements (`vm/abi/type.go:pack`).
pub fn pack_value(t: &AbiType, val: &AbiValue) -> Result<Vec<u8>, AbiError> {
    type_check(t, val)?;
    if t.kind == AbiTypeKind::Slice || t.kind == AbiTypeKind::Array {
        let (AbiValue::Slice(items) | AbiValue::Array(items)) = val else {
            return Err(AbiError::PackFailed);
        };
        let elem_ty = t.elem.as_deref().ok_or(AbiError::InvalidArrayType)?;
        let offset_req = elem_ty.requires_length_prefix();
        let mut offset = if offset_req {
            elem_ty.type_size() * items.len()
        } else {
            0
        };
        let mut offsets = Vec::new();
        let mut packed = Vec::new();

        for item in items {
            let encoded = pack_value(elem_ty, item)?;
            if offset_req {
                offsets.extend_from_slice(&u256(I512::from_u64(offset as u64)));
                offset += encoded.len();
            }
            packed.extend_from_slice(&encoded);
        }
        offsets.extend_from_slice(&packed);
        if t.kind == AbiTypeKind::Slice {
            return Ok(pack_bytes_slice(&offsets, items.len()));
        }
        return Ok(offsets);
    }
    pack_element(t, val)
}
