//! ABI parsing, packing, and unpacking errors.
//!
//! 1:1 port of Go `vm/abi/error.go`, preserving exact Go error message formatting.

use std::fmt;

use zenon_common::encoding::hex::encode_hex;
use zenon_common::math::U512;

/// Errors returned by Zenon ABI parsing, packing, and unpacking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbiError {
    BadBool,
    EmptyInput,
    InputTooLong,
    CouldNotLocateNamedMethod,
    CouldNotLocateNamedVariable,
    MethodIdNotSpecified,
    InvalidEmptyVariableInput,
    InvalidZeroVariableSize,
    InvalidArrayTypeFormatting,
    PackFailed,
    PureUnderscoredOutput,
    InvalidFixedBytesType,
    FixedBytesTooWide,
    FixedBytesInputShort,
    InvalidArrayType,
    ArgumentJson(String),
    Json(String),
    MethodNotFound(String),
    NoMethodId([u8; 4]),
    VariableNotFound(String),
    TypeMismatch {
        expected: String,
        got: String,
    },
    ParsingVariableSize(String),
    UnsupportedArgType(String),
    InvalidAbiType(String),
    ArraySizeOverflow {
        size: usize,
        elem_size: usize,
    },
    UnknownType(String),
    WrongPackedLength(usize),
    ArgLengthMismatch {
        got: usize,
        want: usize,
    },
    NegativeInputSize(isize),
    ArrayOffsetOverflow {
        offset: usize,
        output_len: usize,
    },
    InsufficientLength {
        output_len: usize,
        require: usize,
    },
    BigSliceOffsetOverflow {
        offset_end: U512,
        output_len: usize,
    },
    BigOffsetOverflow(U512),
    BigLengthOverflow(U512),
    InsufficientBigLength {
        output_len: usize,
        require: U512,
    },
    AliasedDynamicElements {
        decoded: usize,
        length: usize,
        output_len: usize,
    },
    InvalidUtf8,
}

impl fmt::Display for AbiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadBool => f.write_str("abi: improperly encoded boolean value"),
            Self::EmptyInput => f.write_str("unmarshalling empty output"),
            Self::InputTooLong => f.write_str("unmarshalling too long input"),
            Self::CouldNotLocateNamedMethod => f.write_str("abi: could not locate named method"),
            Self::CouldNotLocateNamedVariable => {
                f.write_str("abi: could not locate named variable")
            }
            Self::MethodIdNotSpecified => f.write_str("method id is not specified"),
            Self::InvalidEmptyVariableInput => {
                f.write_str("abi: variable inputs should not be empty")
            }
            Self::InvalidZeroVariableSize => f.write_str("abi: invalid zero variable size"),
            Self::InvalidArrayTypeFormatting => f.write_str("invalid formatting of array type"),
            Self::PackFailed => f.write_str("abi: pack element failed"),
            Self::PureUnderscoredOutput => {
                f.write_str("abi: purely underscored output cannot unpack to struct")
            }
            Self::InvalidFixedBytesType => {
                f.write_str("abi: invalid type in call to make fixed byte array")
            }
            Self::FixedBytesTooWide => f.write_str("abi: fixed byte array wider than one word"),
            Self::FixedBytesInputShort => {
                f.write_str("abi: input shorter than the fixed byte array")
            }
            Self::InvalidArrayType => {
                f.write_str("abi: invalid type in array/slice unpacking stage")
            }
            Self::ArgumentJson(s) => write!(f, "argument json err: {s}"),
            Self::Json(s) => write!(f, "json decode error: {s}"),
            Self::MethodNotFound(s) => write!(f, "method '{s}' not found"),
            Self::NoMethodId(id) => write!(f, "no method with id: 0x{}", encode_hex(id)),
            Self::VariableNotFound(s) => write!(f, "variable '{s}' not found"),
            Self::TypeMismatch { expected, got } => {
                write!(f, "abi: cannot use {got} as type {expected} as argument")
            }
            Self::ParsingVariableSize(s) => write!(f, "abi: error parsing variable size: {s}"),
            Self::UnsupportedArgType(s) => write!(f, "abi: unsupported arg type: {s}"),
            Self::InvalidAbiType(s) => write!(f, "invalid ABI type: {s:?}"),
            Self::ArraySizeOverflow { size, elem_size } => {
                write!(
                    f,
                    "abi: array size {size} overflows with element size {elem_size}"
                )
            }
            Self::UnknownType(s) => write!(f, "abi: unknown type {s}"),
            Self::WrongPackedLength(n) => {
                write!(f, "abi: wrong length, expected single value, got {n}")
            }
            Self::ArgLengthMismatch { got, want } => {
                write!(f, "argument count mismatch: {got} for {want}")
            }
            Self::NegativeInputSize(n) => {
                write!(f, "cannot marshal input to array, size is negative ({n})")
            }
            Self::ArrayOffsetOverflow { offset, output_len } => write!(
                f,
                "abi: cannot marshal in to go array: offset {offset} would go over slice boundary (len={output_len})"
            ),
            Self::InsufficientLength {
                output_len,
                require,
            } => write!(
                f,
                "abi: cannot marshal in to go type: length insufficient {output_len} require {require}"
            ),
            Self::BigSliceOffsetOverflow {
                offset_end,
                output_len,
            } => write!(
                f,
                "abi: cannot marshal in to go slice: offset {offset_end} would go over slice boundary (len={output_len})"
            ),
            Self::BigOffsetOverflow(n) => write!(f, "abi offset larger than int64: {n}"),
            Self::BigLengthOverflow(n) => write!(f, "abi length larger than int64: {n}"),
            Self::InsufficientBigLength {
                output_len,
                require,
            } => write!(
                f,
                "abi: cannot marshal in to go type: length insufficient {output_len} require {require}"
            ),
            Self::AliasedDynamicElements {
                decoded,
                length,
                output_len,
            } => write!(
                f,
                "abi: aliased dynamic elements exceed the input byte budget: {decoded} bytes decoded, next element {length} bytes, input {output_len} bytes"
            ),
            Self::InvalidUtf8 => f.write_str("abi: invalid UTF-8 in string value"),
        }
    }
}

impl std::error::Error for AbiError {}
