//! ABI parsing, packing, and unpacking errors.
//!
//! Unpacking and lookup errors carry the texts of go-zenon-v1 `internal/codec/abi`.

use std::fmt;

/// Errors returned by Zenon ABI parsing, packing, and unpacking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbiError {
    BadBool,
    /// Call data of a method with arguments that holds no more than a selector.
    MethodDataTooShort {
        name: String,
        len: usize,
    },
    /// Call data of a method without arguments that is not exactly a selector.
    EmptyMethodDataLength {
        name: String,
        len: usize,
    },
    SelectorMismatch(String),
    MethodHasNoInputs(String),
    MethodHasInputs {
        name: String,
        count: usize,
    },
    EmptyVariableData(String),
    /// A stored variable whose value did not decode.
    VariableData {
        name: String,
        source: Box<AbiError>,
    },
    /// The argument at `index` did not decode.
    Argument {
        index: usize,
        ty: String,
        source: Box<AbiError>,
    },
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
    UnknownSelector,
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
    ArgLengthMismatch {
        got: usize,
        want: usize,
    },
    NegativeInputSize(isize),
    /// An offset or length word above `u64::MAX` (`None`) or `i64::MAX`.
    WordOverflowsInt(Option<u64>),
    OffsetOutOfBounds {
        offset: usize,
        output_len: usize,
    },
    PayloadTooLong {
        kind: &'static str,
        len: usize,
        remaining: usize,
    },
    ArrayTooLong {
        size: usize,
        remaining: usize,
    },
    ElementOffsetOutOfBounds {
        index: usize,
        offset: usize,
        output_len: usize,
    },
    ElementTooLong {
        index: usize,
        len: usize,
        remaining: usize,
    },
    InsufficientLength {
        output_len: usize,
        require: usize,
    },
    AliasedDynamicElements,
    InvalidUtf8,
}

impl fmt::Display for AbiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadBool => f.write_str("abi: improperly encoded boolean value"),
            Self::MethodDataTooShort { name, len } => write!(
                f,
                "abi: invalid method data: method {name} requires > 4 bytes, got {len}"
            ),
            Self::EmptyMethodDataLength { name, len } => write!(
                f,
                "abi: invalid method data: empty method {name} requires 4 bytes, got {len}"
            ),
            Self::SelectorMismatch(name) => {
                write!(f, "abi: invalid method data: selector mismatch for {name}")
            }
            Self::MethodHasNoInputs(name) => write!(
                f,
                "abi: invalid method data: method {name} has no inputs; use UnpackEmptyMethod"
            ),
            Self::MethodHasInputs { name, count } => write!(
                f,
                "abi: invalid method data: method {name} expects {count} arguments"
            ),
            Self::EmptyVariableData(name) => write!(
                f,
                "abi: invalid variable data: empty data for variable {name}"
            ),
            Self::VariableData { name, source } => {
                write!(f, "abi: invalid variable data: variable {name}: {source}")
            }
            Self::Argument { index, ty, source } => {
                write!(f, "abi: unpacking arg {index} ({ty}): {source}")
            }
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
            Self::MethodNotFound(s) => write!(f, "abi: method not found: {s}"),
            Self::UnknownSelector => f.write_str("abi: method not found"),
            Self::VariableNotFound(s) => write!(f, "abi: variable not found: {s}"),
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
            Self::ArgLengthMismatch { got, want } => {
                write!(f, "argument count mismatch: {got} for {want}")
            }
            Self::NegativeInputSize(n) => {
                write!(f, "cannot marshal input to array, size is negative ({n})")
            }
            Self::WordOverflowsInt(None) => f.write_str("abi: length/offset overflows int"),
            Self::WordOverflowsInt(Some(n)) => write!(f, "abi: length/offset {n} overflows int"),
            Self::OffsetOutOfBounds { offset, output_len } => {
                write!(f, "abi: offset {offset} exceeds output length {output_len}")
            }
            Self::PayloadTooLong {
                kind,
                len,
                remaining,
            } => write!(
                f,
                "abi: {kind} length {len} exceeds remaining output {remaining}"
            ),
            Self::ArrayTooLong { size, remaining } => write!(
                f,
                "abi: slice/array size {size} exceeds output length {remaining}"
            ),
            Self::ElementOffsetOutOfBounds {
                index,
                offset,
                output_len,
            } => write!(
                f,
                "abi: dynamic element {index} offset {offset} out of bounds ({output_len})"
            ),
            Self::ElementTooLong {
                index,
                len,
                remaining,
            } => write!(
                f,
                "abi: dynamic element {index} length {len} exceeds remaining output {remaining}"
            ),
            Self::InsufficientLength {
                output_len,
                require,
            } => write!(
                f,
                "abi: cannot marshal in to go type: length insufficient {output_len} require {require}"
            ),
            Self::AliasedDynamicElements => {
                f.write_str("abi: aliased dynamic elements exceed the input byte budget")
            }
            Self::InvalidUtf8 => f.write_str("abi: invalid UTF-8 in string value"),
        }
    }
}

impl std::error::Error for AbiError {}
