//! ABI parsing, packing, and unpacking errors.
//!
//! 1:1 port of Go `vm/abi/error.go`, preserving exact Go error message formatting.

use num_bigint::BigInt;

/// Errors returned by Zenon ABI parsing, packing, and unpacking.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AbiError {
    #[error("abi: improperly encoded boolean value")]
    BadBool,
    #[error("unmarshalling empty output")]
    EmptyInput,
    #[error("unmarshalling too long input")]
    InputTooLong,
    #[error("abi: could not locate named method")]
    CouldNotLocateNamedMethod,
    #[error("abi: could not locate named variable")]
    CouldNotLocateNamedVariable,
    #[error("method id is not specified")]
    MethodIdNotSpecified,
    #[error("abi: variable inputs should not be empty")]
    InvalidEmptyVariableInput,
    #[error("abi: invalid zero variable size")]
    InvalidZeroVariableSize,
    #[error("invalid formatting of array type")]
    InvalidArrayTypeFormatting,
    #[error("abi: pack element failed")]
    PackFailed,
    #[error("abi: purely underscored output cannot unpack to struct")]
    PureUnderscoredOutput,
    #[error("abi: invalid type in call to make fixed byte array")]
    InvalidFixedBytesType,
    #[error("abi: fixed byte array wider than one word")]
    FixedBytesTooWide,
    #[error("abi: input shorter than the fixed byte array")]
    FixedBytesInputShort,
    #[error("abi: invalid type in array/slice unpacking stage")]
    InvalidArrayType,

    #[error("argument json err: {0}")]
    ArgumentJson(String),
    #[error("json decode error: {0}")]
    Json(String),
    #[error("method '{0}' not found")]
    MethodNotFound(String),
    #[error("no method with id: 0x{}", hex::encode(.0))]
    NoMethodId([u8; 4]),
    #[error("variable '{0}' not found")]
    VariableNotFound(String),

    #[error("abi: cannot use {got} as type {expected} as argument")]
    TypeMismatch { expected: String, got: String },
    #[error("abi: error parsing variable size: {0}")]
    ParsingVariableSize(String),
    #[error("abi: unsupported arg type: {0}")]
    UnsupportedArgType(String),
    #[error("invalid ABI type: {0:?}")]
    InvalidAbiType(String),
    #[error("abi: array size {size} overflows with element size {elem_size}")]
    ArraySizeOverflow { size: usize, elem_size: usize },
    #[error("abi: unknown type {0}")]
    UnknownType(String),

    #[error("abi: wrong length, expected single value, got {0}")]
    WrongPackedLength(usize),
    #[error("argument count mismatch: {got} for {want}")]
    ArgLengthMismatch { got: usize, want: usize },

    #[error("cannot marshal input to array, size is negative ({0})")]
    NegativeInputSize(isize),
    #[error(
        "abi: cannot marshal in to go array: offset {offset} would go over slice boundary (len={output_len})"
    )]
    ArrayOffsetOverflow { offset: usize, output_len: usize },
    #[error(
        "abi: cannot marshal in to go type: length insufficient {output_len} require {require}"
    )]
    InsufficientLength { output_len: usize, require: usize },
    #[error(
        "abi: cannot marshal in to go slice: offset {offset_end} would go over slice boundary (len={output_len})"
    )]
    BigSliceOffsetOverflow {
        offset_end: BigInt,
        output_len: usize,
    },
    #[error("abi offset larger than int64: {0}")]
    BigOffsetOverflow(BigInt),
    #[error("abi length larger than int64: {0}")]
    BigLengthOverflow(BigInt),
    #[error(
        "abi: cannot marshal in to go type: length insufficient {output_len} require {require}"
    )]
    InsufficientBigLength { output_len: usize, require: BigInt },
    #[error(
        "abi: aliased dynamic elements exceed the input byte budget: {decoded} bytes decoded, next element {length} bytes, input {output_len} bytes"
    )]
    AliasedDynamicElements {
        decoded: usize,
        length: usize,
        output_len: usize,
    },
    #[error("abi: invalid UTF-8 in string value")]
    InvalidUtf8,
}
