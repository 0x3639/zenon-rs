//! Typed ABI value representation and stack-backed conversion traits/helpers.

use zenon_common::math::{I512, U256, U512};
use zenon_common::types::{Address, Hash, ZenonTokenStandard};

use super::error::AbiError;
use super::go_string::GoString;

/// A dynamically typed value accepted by [`super::AbiContract::pack_method`] / `pack_variable`
/// and returned by `unpack_method` / `unpack_variable` / `unpack_values`.
///
/// Big integers (`int256`/`uint256` and `> 64`-bit widths) are stored inline as stack [`I512`]
/// so negative `int256` values and `> 2^256` intermediates (e.g. `12 * amount` in
/// `LiquidityStakeMethod`) pack cleanly via `I512::to_u256_twos_complement()` with zero heap
/// allocations (`docs/NUMERIC_BOUNDS.md` B5).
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
    BigInt(I512),
    Bool(bool),
    String(String),
    /// Non-UTF-8 byte sequence decoded from an ABI `string` slot (matching Go `string([]byte)`).
    RawString(Vec<u8>),
    Bytes(Vec<u8>),
    FixedBytes(Vec<u8>),
    Address(Address),
    TokenStandard(ZenonTokenStandard),
    Hash(Hash),
    Slice(Vec<AbiValue>),
    Array(Vec<AbiValue>),
}

/// Converts a decoded [`AbiValue`] into a strongly typed Rust value.
pub trait FromAbiValue: Sized {
    fn from_abi(val: AbiValue) -> Result<Self, AbiError>;
}

/// Encodes a strongly typed Rust value into an [`AbiValue`] for ABI packing.
pub trait ToAbiValue {
    fn to_abi(&self) -> AbiValue;
}

macro_rules! abi_scalar_into {
    ($(($method:ident, $variant:ident, $ty:ty, $label:literal)),+ $(,)?) => {
        impl AbiValue {
            $(
                pub fn $method(self) -> Result<$ty, AbiError> {
                    match self {
                        Self::$variant(v) => Ok(v),
                        other => Err(AbiError::TypeMismatch {
                            expected: $label.to_owned(),
                            got: other.type_name(),
                        }),
                    }
                }
            )+
        }
        $(
            impl FromAbiValue for $ty {
                #[inline]
                fn from_abi(val: AbiValue) -> Result<Self, AbiError> {
                    val.$method()
                }
            }
            impl ToAbiValue for $ty {
                #[inline]
                fn to_abi(&self) -> AbiValue {
                    AbiValue::$variant(*self)
                }
            }
            impl From<$ty> for AbiValue {
                #[inline]
                fn from(v: $ty) -> Self {
                    Self::$variant(v)
                }
            }
        )+
    };
}

abi_scalar_into! {
    (into_u8, Uint8, u8, "uint8"),
    (into_u16, Uint16, u16, "uint16"),
    (into_u32, Uint32, u32, "uint32"),
    (into_u64, Uint64, u64, "uint64"),
    (into_i8, Int8, i8, "int8"),
    (into_i16, Int16, i16, "int16"),
    (into_i32, Int32, i32, "int32"),
    (into_i64, Int64, i64, "int64"),
    (into_big_int, BigInt, I512, "*big.Int"),
    (into_bool, Bool, bool, "bool"),
    (into_address, Address, Address, "address"),
    (into_token_standard, TokenStandard, ZenonTokenStandard, "tokenStandard"),
    (into_hash, Hash, Hash, "hash"),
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

    /// Alias for [`Self::into_big_int`].
    #[inline]
    pub fn into_i512(self) -> Result<I512, AbiError> {
        self.into_big_int()
    }

    /// Extracts a non-negative `<= U256::MAX` integer value.
    pub fn into_u256(self) -> Result<U256, AbiError> {
        let v = self.into_big_int()?;
        if v.is_negative() {
            return Err(AbiError::TypeMismatch {
                expected: "uint256".to_owned(),
                got: "*big.Int".to_owned(),
            });
        }
        v.mag
            .try_narrow::<4>()
            .ok_or_else(|| AbiError::TypeMismatch {
                expected: "uint256".to_owned(),
                got: "*big.Int".to_owned(),
            })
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
        Vec::<Address>::from_abi(self)
    }
    pub fn into_vec_hash(self) -> Result<Vec<Hash>, AbiError> {
        Vec::<Hash>::from_abi(self)
    }
    pub fn into_vec_string(self) -> Result<Vec<String>, AbiError> {
        Vec::<String>::from_abi(self)
    }
    pub fn into_vec_go_string(self) -> Result<Vec<GoString>, AbiError> {
        Vec::<GoString>::from_abi(self)
    }
    pub fn into_vec_u32(self) -> Result<Vec<u32>, AbiError> {
        Vec::<u32>::from_abi(self)
    }
    pub fn into_vec_big_int(self) -> Result<Vec<I512>, AbiError> {
        Vec::<I512>::from_abi(self)
    }
    pub fn into_vec_bytes(self) -> Result<Vec<Vec<u8>>, AbiError> {
        Vec::<Vec<u8>>::from_abi(self)
    }
}

impl FromAbiValue for U256 {
    #[inline]
    fn from_abi(val: AbiValue) -> Result<Self, AbiError> {
        val.into_u256()
    }
}
impl FromAbiValue for String {
    #[inline]
    fn from_abi(val: AbiValue) -> Result<Self, AbiError> {
        val.into_string()
    }
}
impl FromAbiValue for GoString {
    #[inline]
    fn from_abi(val: AbiValue) -> Result<Self, AbiError> {
        val.into_go_string()
    }
}
impl FromAbiValue for Vec<u8> {
    #[inline]
    fn from_abi(val: AbiValue) -> Result<Self, AbiError> {
        val.into_bytes()
    }
}

impl ToAbiValue for U256 {
    #[inline]
    fn to_abi(&self) -> AbiValue {
        AbiValue::BigInt(I512::from_uint(self.widen::<8>()))
    }
}
impl ToAbiValue for U512 {
    #[inline]
    fn to_abi(&self) -> AbiValue {
        AbiValue::BigInt(I512::from_uint(*self))
    }
}
impl ToAbiValue for String {
    #[inline]
    fn to_abi(&self) -> AbiValue {
        AbiValue::String(self.clone())
    }
}
impl ToAbiValue for GoString {
    #[inline]
    fn to_abi(&self) -> AbiValue {
        AbiValue::from(self)
    }
}
impl ToAbiValue for Vec<u8> {
    #[inline]
    fn to_abi(&self) -> AbiValue {
        AbiValue::Bytes(self.clone())
    }
}

macro_rules! impl_abi_vec {
    ($($elem:ty),+ $(,)?) => {
        $(
            impl FromAbiValue for Vec<$elem> {
                fn from_abi(val: AbiValue) -> Result<Self, AbiError> {
                    val.into_vec()?.into_iter().map(<$elem as FromAbiValue>::from_abi).collect()
                }
            }
            impl ToAbiValue for Vec<$elem> {
                fn to_abi(&self) -> AbiValue {
                    AbiValue::Slice(self.iter().map(ToAbiValue::to_abi).collect())
                }
            }
            impl From<Vec<$elem>> for AbiValue {
                fn from(v: Vec<$elem>) -> Self {
                    Self::Slice(v.iter().map(ToAbiValue::to_abi).collect())
                }
            }
            impl From<&[$elem]> for AbiValue {
                fn from(v: &[$elem]) -> Self {
                    Self::Slice(v.iter().map(ToAbiValue::to_abi).collect())
                }
            }
        )+
    };
}

impl_abi_vec!(Address, Hash, String, GoString, u32, I512, U256, Vec<u8>);

impl From<&I512> for AbiValue {
    #[inline]
    fn from(v: &I512) -> Self {
        Self::BigInt(*v)
    }
}
impl From<U256> for AbiValue {
    #[inline]
    fn from(v: U256) -> Self {
        v.to_abi()
    }
}
impl From<&U256> for AbiValue {
    #[inline]
    fn from(v: &U256) -> Self {
        v.to_abi()
    }
}
impl From<U512> for AbiValue {
    #[inline]
    fn from(v: U512) -> Self {
        v.to_abi()
    }
}
impl From<&U512> for AbiValue {
    #[inline]
    fn from(v: &U512) -> Self {
        v.to_abi()
    }
}
impl From<String> for AbiValue {
    #[inline]
    fn from(v: String) -> Self {
        Self::String(v)
    }
}
impl From<&str> for AbiValue {
    #[inline]
    fn from(v: &str) -> Self {
        Self::String(v.to_owned())
    }
}
impl From<GoString> for AbiValue {
    #[inline]
    fn from(v: GoString) -> Self {
        match String::from_utf8(v.0) {
            Ok(s) => Self::String(s),
            Err(e) => Self::RawString(e.into_bytes()),
        }
    }
}
impl From<&GoString> for AbiValue {
    #[inline]
    fn from(v: &GoString) -> Self {
        match std::str::from_utf8(&v.0) {
            Ok(s) => Self::String(s.to_owned()),
            Err(_) => Self::RawString(v.0.clone()),
        }
    }
}
impl From<Vec<u8>> for AbiValue {
    #[inline]
    fn from(v: Vec<u8>) -> Self {
        Self::Bytes(v)
    }
}
impl From<&[u8]> for AbiValue {
    #[inline]
    fn from(v: &[u8]) -> Self {
        Self::Bytes(v.to_vec())
    }
}
