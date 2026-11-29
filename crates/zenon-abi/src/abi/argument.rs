//! Ordered ABI argument tuples (`Argument`, `Arguments`) with `pack` and `unpack_values`.
//!
//! 1:1 port of Go `vm/abi/argument.go`.

use num_bigint::BigInt;
use serde::Deserialize;

use super::error::AbiError;
use super::numbers::{u256, WORD_SIZE};
use super::pack::{pack_value, type_check};
use super::type_def::{AbiType, AbiTypeKind};
use super::unpack::to_abi_value;
use super::value::AbiValue;

/// One named, typed ABI parameter (`abi.Argument`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Argument {
    pub name: String,
    pub ty: AbiType,
    pub indexed: bool,
}

#[derive(Default, Deserialize)]
struct RawArgument {
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "type")]
    ty: Option<String>,
    #[serde(default)]
    indexed: Option<bool>,
}

impl Argument {
    /// Creates an unindexed argument with `name` and `ty`.
    pub fn new(name: impl Into<String>, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            ty,
            indexed: false,
        }
    }

    pub(crate) fn from_raw(raw: serde_json::Value) -> Result<Self, AbiError> {
        let parsed = serde_json::from_value::<Option<RawArgument>>(raw)
            .map_err(|e| AbiError::ArgumentJson(e.to_string()))?
            .unwrap_or_default();
        let ty = AbiType::new(parsed.ty.as_deref().unwrap_or(""))?;
        Ok(Self {
            name: parsed.name.unwrap_or_default(),
            ty,
            indexed: parsed.indexed.unwrap_or(false),
        })
    }
}

/// Ordered input tuple of an ABI method or variable (`abi.Arguments`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Arguments(pub Vec<Argument>);

impl Arguments {
    pub fn new(args: Vec<Argument>) -> Self {
        Self(args)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    pub fn is_tuple(&self) -> bool {
        self.0.len() > 1
    }

    #[inline]
    pub fn as_slice(&self) -> &[Argument] {
        &self.0
    }

    /// Encodes `args` into ABI binary wire format (`vm/abi/argument.go:Arguments.Pack`).
    pub fn pack(&self, args: &[AbiValue]) -> Result<Vec<u8>, AbiError> {
        if args.len() != self.0.len() {
            return Err(AbiError::ArgLengthMismatch {
                got: args.len(),
                want: self.0.len(),
            });
        }

        // Validate every argument before computing static head offsets or allocating, so huge
        // fixed-array types (e.g. `uint64[1152921504606846975]`) fail cleanly without overflow
        // or OOM.
        for (input, value) in self.0.iter().zip(args.iter()) {
            type_check(&input.ty, value)?;
        }

        let mut variable_input = Vec::new();
        let mut input_offset = 0usize;
        for abi_arg in &self.0 {
            if abi_arg.ty.kind == AbiTypeKind::Array {
                input_offset =
                    input_offset.saturating_add(WORD_SIZE.saturating_mul(abi_arg.ty.size));
            } else {
                input_offset = input_offset.saturating_add(WORD_SIZE);
            }
        }

        let mut ret = Vec::new();
        for (input, value) in self.0.iter().zip(args.iter()) {
            let packed = pack_value(&input.ty, value)?;
            if input.ty.requires_length_prefix() {
                let offset = input_offset.saturating_add(variable_input.len());
                ret.extend_from_slice(&u256(&BigInt::from(offset)));
                variable_input.extend_from_slice(&packed);
            } else {
                ret.extend_from_slice(&packed);
            }
        }
        ret.extend_from_slice(&variable_input);
        Ok(ret)
    }

    /// Decodes ABI-encoded `data` into typed [`AbiValue`]s matching each argument in order
    /// (`vm/abi/argument.go:Arguments.UnpackValues`).
    pub fn unpack_values(&self, data: &[u8]) -> Result<Vec<AbiValue>, AbiError> {
        let mut retval = Vec::with_capacity(self.0.len());
        let mut virtual_args = 0usize;
        for (index, arg) in self.0.iter().enumerate() {
            let slot_index = index.saturating_add(virtual_args).saturating_mul(WORD_SIZE);
            let value = to_abi_value(slot_index, &arg.ty, data)?;
            if arg.ty.kind == AbiTypeKind::Array {
                virtual_args =
                    virtual_args.saturating_add(arg.ty.array_total_len().saturating_sub(1));
            }
            retval.push(value);
        }
        Ok(retval)
    }
}

/// Strips leading `'_'` characters and uppercases the first remaining ASCII byte
/// (`vm/abi/argument.go:capitalise`).
pub fn capitalise(mut input: &str) -> String {
    while let Some(rest) = input.strip_prefix('_') {
        input = rest;
    }
    let mut chars = input.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(input.len());
    for c in first.to_uppercase() {
        out.push(c);
    }
    out.push_str(chars.as_str());
    out
}
