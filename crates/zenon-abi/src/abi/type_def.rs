//! Zenon ABI type representation and string parser.
//!
//! 1:1 port of Go `vm/abi/type.go`.

use std::fmt;
use std::mem::size_of;
use std::sync::LazyLock;

use regex::Regex;
use zenon_common::types::{ADDRESS_SIZE, HASH_SIZE, ZENON_TOKEN_STANDARD_SIZE};

use super::error::AbiError;
use super::numbers::WORD_SIZE;

static TYPE_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([a-zA-Z]+)([0-9]+)?").expect("valid type regex"));

static ARRAY_CELL_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[([0-9]*)\]$").expect("valid array cell regex"));

/// Discriminant of a supported Zenon ABI argument type (`abi.IntTy`..`abi.HashTy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AbiTypeKind {
    Int = 0,
    Uint = 1,
    Bool = 2,
    String = 3,
    Slice = 4,
    Array = 5,
    Address = 6,
    TokenStandard = 7,
    FixedBytes = 8,
    Bytes = 9,
    Hash = 10,
}

/// Parsed Zenon ABI type descriptor (`abi.Type`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbiType {
    pub elem: Option<Box<AbiType>>,
    pub size: usize,
    pub kind: AbiTypeKind,
    pub string_kind: String,
}

impl AbiType {
    /// Parses a Zenon ABI type declaration (e.g. `"uint256"`, `"address[]"`, `"string[2]"`,
    /// `"tokenStandard"`, `"hash"`, `"bytes32"`).
    ///
    /// Matches Go `abi.NewType` grammar, bounds, and overflow checks 1:1.
    pub fn new(t: &str) -> Result<Self, AbiError> {
        if t == "uint" || t == "int" {
            return Err(AbiError::UnsupportedArgType(t.to_owned()));
        }

        let open_count = t.matches('[').count();
        let close_count = t.matches(']').count();
        if open_count != close_count || open_count > 1 {
            return Err(AbiError::UnsupportedArgType(t.to_owned()));
        }

        if open_count != 0 {
            let idx = t.rfind('[').expect("open_count == 1");
            let embedded = Self::new(&t[..idx])?;
            let sliced = &t[idx..];
            let Some(cell) = ARRAY_CELL_REGEX.captures(sliced) else {
                return Err(AbiError::InvalidArrayTypeFormatting);
            };
            let len_str = cell.get(1).map_or("", |m| m.as_str());
            if len_str.is_empty() {
                return Ok(Self {
                    elem: Some(Box::new(embedded)),
                    size: 0,
                    kind: AbiTypeKind::Slice,
                    string_kind: t.to_owned(),
                });
            }
            let parsed_size: isize = len_str.parse().map_err(|e: std::num::ParseIntError| {
                AbiError::ParsingVariableSize(e.to_string())
            })?;
            if parsed_size == 0 {
                return Err(AbiError::InvalidZeroVariableSize);
            }
            let size = parsed_size as usize;
            let elem_size = embedded.go_type_size();
            if elem_size > 0 && size > (isize::MAX as usize) / elem_size {
                return Err(AbiError::ArraySizeOverflow { size, elem_size });
            }
            return Ok(Self {
                elem: Some(Box::new(embedded)),
                size,
                kind: AbiTypeKind::Array,
                string_kind: t.to_owned(),
            });
        }

        let Some(caps) = TYPE_REGEX.captures(t) else {
            return Err(AbiError::InvalidAbiType(t.to_owned()));
        };
        let var_type = caps.get(1).map_or("", |m| m.as_str());
        let var_size: usize = match caps.get(2) {
            Some(m) => {
                let parsed: isize = m.as_str().parse().map_err(|e: std::num::ParseIntError| {
                    AbiError::ParsingVariableSize(e.to_string())
                })?;
                if parsed == 0 {
                    return Err(AbiError::InvalidZeroVariableSize);
                }
                parsed as usize
            }
            None => 0,
        };

        let (kind, size) = match var_type {
            "int" => (AbiTypeKind::Int, var_size),
            "uint" => (AbiTypeKind::Uint, var_size),
            "bool" => (AbiTypeKind::Bool, 0),
            "address" => (AbiTypeKind::Address, ADDRESS_SIZE),
            "tokenStandard" => (AbiTypeKind::TokenStandard, ZENON_TOKEN_STANDARD_SIZE),
            "string" => (AbiTypeKind::String, 0),
            "bytes" => {
                if var_size == 0 {
                    (AbiTypeKind::Bytes, 0)
                } else {
                    if var_size > WORD_SIZE {
                        return Err(AbiError::FixedBytesTooWide);
                    }
                    (AbiTypeKind::FixedBytes, var_size)
                }
            }
            "hash" => (AbiTypeKind::Hash, HASH_SIZE),
            _ => return Err(AbiError::UnsupportedArgType(t.to_owned())),
        };

        Ok(Self {
            elem: None,
            size,
            kind,
            string_kind: t.to_owned(),
        })
    }

    /// Returns whether this type encodes out-of-line behind a byte-offset word and length prefix.
    ///
    /// NOTE (Zenon quirk, `vm/abi/type.go:234-236`): `AbiTypeKind::Array` returns `false` even
    /// when its elements are dynamic (`string[N]`, `bytes[N]`).
    #[inline]
    pub fn requires_length_prefix(&self) -> bool {
        matches!(
            self.kind,
            AbiTypeKind::String | AbiTypeKind::Bytes | AbiTypeKind::Slice
        )
    }

    /// Returns the Go `reflect.Type.Size()` equivalent in bytes on the target architecture,
    /// used by [`AbiType::new`] to replicate Go's array-size overflow boundary (issue #197).
    pub(crate) fn go_type_size(&self) -> usize {
        let ptr_size = size_of::<usize>();
        match self.kind {
            AbiTypeKind::Int | AbiTypeKind::Uint => match self.size {
                8 => 1,
                16 => 2,
                32 => 4,
                64 => 8,
                _ => ptr_size, // *big.Int
            },
            AbiTypeKind::Bool => 1,
            AbiTypeKind::Address => ADDRESS_SIZE,
            AbiTypeKind::TokenStandard => ZENON_TOKEN_STANDARD_SIZE,
            AbiTypeKind::Hash => HASH_SIZE,
            AbiTypeKind::FixedBytes => self.size,
            AbiTypeKind::String => 2 * ptr_size, // Go string header (ptr + len)
            AbiTypeKind::Bytes | AbiTypeKind::Slice => 3 * ptr_size, // Go slice header (ptr + len + cap)
            AbiTypeKind::Array => self
                .elem
                .as_deref()
                .map_or(0, |e| self.size.saturating_mul(e.go_type_size())),
        }
    }

    /// Returns the static head size in bytes occupied by this type (`vm/abi/type.go:246-255`).
    pub fn type_size(&self) -> usize {
        if self.kind == AbiTypeKind::Array {
            if let Some(elem) = self.elem.as_deref() {
                if !elem.requires_length_prefix() {
                    if elem.kind == AbiTypeKind::Array {
                        return self.size.saturating_mul(elem.type_size());
                    }
                    return self.size.saturating_mul(WORD_SIZE);
                }
            }
        }
        WORD_SIZE
    }

    /// Returns the full element count of a (possibly nested) fixed-size array
    /// (`vm/abi/argument.go:140-151`).
    pub fn array_total_len(&self) -> usize {
        let mut size = self.size;
        let mut cur = self.elem.as_deref();
        while let Some(inner) = cur {
            if inner.kind != AbiTypeKind::Array {
                break;
            }
            size = size.saturating_mul(inner.size);
            cur = inner.elem.as_deref();
        }
        size
    }

    /// Returns the inline byte stride of an element inside a fixed-size array
    /// (`vm/abi/unpack.go:74-83`).
    pub fn full_elem_size(&self) -> usize {
        let mut size = WORD_SIZE;
        let mut cur = self;
        while cur.kind == AbiTypeKind::Array {
            size = size.saturating_mul(cur.size);
            match cur.elem.as_deref() {
                Some(inner) => cur = inner,
                None => break,
            }
        }
        size
    }
}

impl fmt::Display for AbiType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.string_kind)
    }
}
