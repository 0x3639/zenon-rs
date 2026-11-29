//! Typed ABI value representation and conversion helpers.

use num_bigint::BigInt;
use zenon_common::types::{Address, Hash, ZenonTokenStandard};

use super::error::AbiError;
use super::go_string::GoString;

/// A dynamically typed value accepted by [`super::AbiContract::pack_method`] / `pack_variable`
/// and returned by `unpack_method` / `unpack_variable` / `unpack_values`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbiValue {
    Int8(i8),
    Int16(i16),
    Int32(i32),
    Int64(i64),
    Uint8(u8),
    Uint16(u16),
    Uint32(u32),
    Uint64(u64),
    BigInt(BigInt),
    Bool(bool),
    String(String),
    /// Non-UTF-8 byte sequence decoded from an ABI `string` slot (matching Go `string([]byte)`
    /// which accepts arbitrary bytes without rejecting invalid UTF-8).
    RawString(Vec<u8>),
    Bytes(Vec<u8>),
    FixedBytes(Vec<u8>),
    Address(Address),
    TokenStandard(ZenonTokenStandard),
    Hash(Hash),
    Slice(Vec<AbiValue>),
    Array(Vec<AbiValue>),
}

impl AbiValue {
    /// Human-readable Rust/Go-like type label for error reporting.
    pub fn type_name(&self) -> String {
        match self {
            Self::Int8(_) => "int8".to_owned(),
            Self::Int16(_) => "int16".to_owned(),
            Self::Int32(_) => "int32".to_owned(),
            Self::Int64(_) => "int64".to_owned(),
            Self::Uint8(_) => "uint8".to_owned(),
            Self::Uint16(_) => "uint16".to_owned(),
            Self::Uint32(_) => "uint32".to_owned(),
            Self::Uint64(_) => "uint64".to_owned(),
            Self::BigInt(_) => "*big.Int".to_owned(),
            Self::Bool(_) => "bool".to_owned(),
            Self::String(_) | Self::RawString(_) => "string".to_owned(),
            Self::Bytes(b) => format!("[]uint8(len={})", b.len()),
            Self::FixedBytes(b) => format!("[{}]uint8", b.len()),
            Self::Address(_) => "types.Address".to_owned(),
            Self::TokenStandard(_) => "types.ZenonTokenStandard".to_owned(),
            Self::Hash(_) => "types.Hash".to_owned(),
            Self::Slice(v) => format!("slice(len={})", v.len()),
            Self::Array(v) => format!("array(len={})", v.len()),
        }
    }

    pub fn into_u8(self) -> Result<u8, AbiError> {
        match self {
            Self::Uint8(v) => Ok(v),
            other => Err(AbiError::TypeMismatch {
                expected: "uint8".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_u16(self) -> Result<u16, AbiError> {
        match self {
            Self::Uint16(v) => Ok(v),
            other => Err(AbiError::TypeMismatch {
                expected: "uint16".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_u32(self) -> Result<u32, AbiError> {
        match self {
            Self::Uint32(v) => Ok(v),
            other => Err(AbiError::TypeMismatch {
                expected: "uint32".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_u64(self) -> Result<u64, AbiError> {
        match self {
            Self::Uint64(v) => Ok(v),
            other => Err(AbiError::TypeMismatch {
                expected: "uint64".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_i8(self) -> Result<i8, AbiError> {
        match self {
            Self::Int8(v) => Ok(v),
            other => Err(AbiError::TypeMismatch {
                expected: "int8".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_i16(self) -> Result<i16, AbiError> {
        match self {
            Self::Int16(v) => Ok(v),
            other => Err(AbiError::TypeMismatch {
                expected: "int16".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_i32(self) -> Result<i32, AbiError> {
        match self {
            Self::Int32(v) => Ok(v),
            other => Err(AbiError::TypeMismatch {
                expected: "int32".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_i64(self) -> Result<i64, AbiError> {
        match self {
            Self::Int64(v) => Ok(v),
            other => Err(AbiError::TypeMismatch {
                expected: "int64".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_big_int(self) -> Result<BigInt, AbiError> {
        match self {
            Self::BigInt(v) => Ok(v),
            other => Err(AbiError::TypeMismatch {
                expected: "*big.Int".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_bool(self) -> Result<bool, AbiError> {
        match self {
            Self::Bool(v) => Ok(v),
            other => Err(AbiError::TypeMismatch {
                expected: "bool".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_string(self) -> Result<String, AbiError> {
        match self {
            Self::String(s) => Ok(s),
            Self::RawString(bytes) => String::from_utf8(bytes).map_err(|_| AbiError::InvalidUtf8),
            other => Err(AbiError::TypeMismatch {
                expected: "string".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    /// Extracts an ABI `string` value preserving arbitrary raw bytes (NEVER returns `InvalidUtf8`).
    ///
    /// Matches Go `vm/abi/unpack.go` (`string(bytes)`), which accepts non-UTF-8 byte sequences on
    /// consensus paths without error.
    pub fn into_go_string(self) -> Result<GoString, AbiError> {
        match self {
            Self::String(s) => Ok(GoString(s.into_bytes())),
            Self::RawString(bytes) => Ok(GoString(bytes)),
            other => Err(AbiError::TypeMismatch {
                expected: "string".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_bytes(self) -> Result<Vec<u8>, AbiError> {
        match self {
            Self::Bytes(b) | Self::FixedBytes(b) => Ok(b),
            other => Err(AbiError::TypeMismatch {
                expected: "bytes".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_address(self) -> Result<Address, AbiError> {
        match self {
            Self::Address(a) => Ok(a),
            other => Err(AbiError::TypeMismatch {
                expected: "address".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_token_standard(self) -> Result<ZenonTokenStandard, AbiError> {
        match self {
            Self::TokenStandard(z) => Ok(z),
            other => Err(AbiError::TypeMismatch {
                expected: "tokenStandard".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_hash(self) -> Result<Hash, AbiError> {
        match self {
            Self::Hash(h) => Ok(h),
            other => Err(AbiError::TypeMismatch {
                expected: "hash".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_vec(self) -> Result<Vec<AbiValue>, AbiError> {
        match self {
            Self::Slice(v) | Self::Array(v) => Ok(v),
            other => Err(AbiError::TypeMismatch {
                expected: "slice/array".to_owned(),
                got: other.type_name(),
            }),
        }
    }

    pub fn into_vec_address(self) -> Result<Vec<Address>, AbiError> {
        self.into_vec()?
            .into_iter()
            .map(Self::into_address)
            .collect()
    }

    pub fn into_vec_hash(self) -> Result<Vec<Hash>, AbiError> {
        self.into_vec()?.into_iter().map(Self::into_hash).collect()
    }

    pub fn into_vec_string(self) -> Result<Vec<String>, AbiError> {
        self.into_vec()?
            .into_iter()
            .map(Self::into_string)
            .collect()
    }

    /// Extracts a `string[]` / `string[N]` preserving arbitrary raw bytes in every element
    /// (NEVER returns `InvalidUtf8`).
    pub fn into_vec_go_string(self) -> Result<Vec<GoString>, AbiError> {
        self.into_vec()?
            .into_iter()
            .map(Self::into_go_string)
            .collect()
    }

    pub fn into_vec_u32(self) -> Result<Vec<u32>, AbiError> {
        self.into_vec()?.into_iter().map(Self::into_u32).collect()
    }

    pub fn into_vec_big_int(self) -> Result<Vec<BigInt>, AbiError> {
        self.into_vec()?
            .into_iter()
            .map(Self::into_big_int)
            .collect()
    }

    pub fn into_vec_bytes(self) -> Result<Vec<Vec<u8>>, AbiError> {
        self.into_vec()?.into_iter().map(Self::into_bytes).collect()
    }
}

impl From<i8> for AbiValue {
    fn from(v: i8) -> Self {
        Self::Int8(v)
    }
}
impl From<i16> for AbiValue {
    fn from(v: i16) -> Self {
        Self::Int16(v)
    }
}
impl From<i32> for AbiValue {
    fn from(v: i32) -> Self {
        Self::Int32(v)
    }
}
impl From<i64> for AbiValue {
    fn from(v: i64) -> Self {
        Self::Int64(v)
    }
}
impl From<u8> for AbiValue {
    fn from(v: u8) -> Self {
        Self::Uint8(v)
    }
}
impl From<u16> for AbiValue {
    fn from(v: u16) -> Self {
        Self::Uint16(v)
    }
}
impl From<u32> for AbiValue {
    fn from(v: u32) -> Self {
        Self::Uint32(v)
    }
}
impl From<u64> for AbiValue {
    fn from(v: u64) -> Self {
        Self::Uint64(v)
    }
}
impl From<BigInt> for AbiValue {
    fn from(v: BigInt) -> Self {
        Self::BigInt(v)
    }
}
impl From<&BigInt> for AbiValue {
    fn from(v: &BigInt) -> Self {
        Self::BigInt(v.clone())
    }
}
impl From<bool> for AbiValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}
impl From<String> for AbiValue {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}
impl From<&str> for AbiValue {
    fn from(v: &str) -> Self {
        Self::String(v.to_owned())
    }
}
impl From<GoString> for AbiValue {
    fn from(v: GoString) -> Self {
        match String::from_utf8(v.0) {
            Ok(s) => Self::String(s),
            Err(e) => Self::RawString(e.into_bytes()),
        }
    }
}
impl From<&GoString> for AbiValue {
    fn from(v: &GoString) -> Self {
        match std::str::from_utf8(&v.0) {
            Ok(s) => Self::String(s.to_owned()),
            Err(_) => Self::RawString(v.0.clone()),
        }
    }
}
impl From<Vec<u8>> for AbiValue {
    fn from(v: Vec<u8>) -> Self {
        Self::Bytes(v)
    }
}
impl From<&[u8]> for AbiValue {
    fn from(v: &[u8]) -> Self {
        Self::Bytes(v.to_vec())
    }
}
impl From<Address> for AbiValue {
    fn from(v: Address) -> Self {
        Self::Address(v)
    }
}
impl From<ZenonTokenStandard> for AbiValue {
    fn from(v: ZenonTokenStandard) -> Self {
        Self::TokenStandard(v)
    }
}
impl From<Hash> for AbiValue {
    fn from(v: Hash) -> Self {
        Self::Hash(v)
    }
}
impl From<Vec<Address>> for AbiValue {
    fn from(v: Vec<Address>) -> Self {
        Self::Slice(v.into_iter().map(Self::Address).collect())
    }
}
impl From<&[Address]> for AbiValue {
    fn from(v: &[Address]) -> Self {
        Self::Slice(v.iter().copied().map(Self::Address).collect())
    }
}
impl From<Vec<Hash>> for AbiValue {
    fn from(v: Vec<Hash>) -> Self {
        Self::Slice(v.into_iter().map(Self::Hash).collect())
    }
}
impl From<&[Hash]> for AbiValue {
    fn from(v: &[Hash]) -> Self {
        Self::Slice(v.iter().copied().map(Self::Hash).collect())
    }
}
impl From<Vec<String>> for AbiValue {
    fn from(v: Vec<String>) -> Self {
        Self::Slice(v.into_iter().map(Self::String).collect())
    }
}
impl From<&[String]> for AbiValue {
    fn from(v: &[String]) -> Self {
        Self::Slice(v.iter().cloned().map(Self::String).collect())
    }
}
impl From<Vec<GoString>> for AbiValue {
    fn from(v: Vec<GoString>) -> Self {
        Self::Slice(v.into_iter().map(Self::from).collect())
    }
}
impl From<&[GoString]> for AbiValue {
    fn from(v: &[GoString]) -> Self {
        Self::Slice(v.iter().map(Self::from).collect())
    }
}
impl From<Vec<u32>> for AbiValue {
    fn from(v: Vec<u32>) -> Self {
        Self::Slice(v.into_iter().map(Self::Uint32).collect())
    }
}
impl From<&[u32]> for AbiValue {
    fn from(v: &[u32]) -> Self {
        Self::Slice(v.iter().copied().map(Self::Uint32).collect())
    }
}
impl From<Vec<BigInt>> for AbiValue {
    fn from(v: Vec<BigInt>) -> Self {
        Self::Slice(v.into_iter().map(Self::BigInt).collect())
    }
}
impl From<&[BigInt]> for AbiValue {
    fn from(v: &[BigInt]) -> Self {
        Self::Slice(v.iter().cloned().map(Self::BigInt).collect())
    }
}
impl From<Vec<Vec<u8>>> for AbiValue {
    fn from(v: Vec<Vec<u8>>) -> Self {
        Self::Slice(v.into_iter().map(Self::Bytes).collect())
    }
}
impl From<&[Vec<u8>]> for AbiValue {
    fn from(v: &[Vec<u8>]) -> Self {
        Self::Slice(v.iter().cloned().map(Self::Bytes).collect())
    }
}
