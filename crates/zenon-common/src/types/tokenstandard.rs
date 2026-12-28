//! 10-byte Bech32 (`zts1...`) `ZenonTokenStandard` type.
//!
//! 1:1 port of Go `common/types/tokenstandard.go` and `tokenstandard_test.go`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::crypto;
use crate::rlp::{self, RlpError};

use super::bech32::{format_bech32, parse_bech32};
use super::TypeError;

/// Bech32 human-readable part of every Zenon token standard (`"zts"` -> `"zts1..."`).
pub const ZTS_PREFIX: &str = "zts";
/// Raw byte length of a [`ZenonTokenStandard`].
pub const ZENON_TOKEN_STANDARD_SIZE: usize = 10;

/// 10-byte identifier of a ZTS token (`zts1...`).
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ZenonTokenStandard(pub [u8; ZENON_TOKEN_STANDARD_SIZE]);

/// All-zero token standard sentinel (`zts1qqqqqqqqqqqqqqqqtq587y`).
pub const ZERO_TOKEN_STANDARD: ZenonTokenStandard =
    ZenonTokenStandard([0u8; ZENON_TOKEN_STANDARD_SIZE]);

/// Native ZNN coin token standard (`zts1znnxxxxxxxxxxxxx9z4ulx`).
pub const ZNN_TOKEN_STANDARD: ZenonTokenStandard =
    ZenonTokenStandard([0x14, 0xe6, 0x63, 0x18, 0xc6, 0x31, 0x8c, 0x63, 0x18, 0xc6]);

/// Native QSR coin token standard (`zts1qsrxxxxxxxxxxxxxmrhjll`).
pub const QSR_TOKEN_STANDARD: ZenonTokenStandard =
    ZenonTokenStandard([0x04, 0x06, 0x63, 0x18, 0xc6, 0x31, 0x8c, 0x63, 0x18, 0xc6]);

impl ZenonTokenStandard {
    /// All-zero token standard sentinel.
    pub const ZERO: Self = ZERO_TOKEN_STANDARD;
    /// ZNN token standard.
    pub const ZNN: Self = ZNN_TOKEN_STANDARD;
    /// QSR token standard.
    pub const QSR: Self = QSR_TOKEN_STANDARD;

    /// Derives a ZTS from arbitrary data: the first 10 bytes of `SHA3_256(concat(data))`
    /// (`types.NewZenonTokenStandard`).
    pub fn new(data: &[&[u8]]) -> Self {
        let digest = crypto::hash(data);
        let mut raw = [0u8; ZENON_TOKEN_STANDARD_SIZE];
        raw.copy_from_slice(&digest[..ZENON_TOKEN_STANDARD_SIZE]);
        Self(raw)
    }

    /// Builds a `ZenonTokenStandard` from exactly 10 raw bytes (`types.BytesToZTS`).
    pub fn from_bytes(b: &[u8]) -> Result<Self, TypeError> {
        let mut zts = Self::ZERO;
        zts.set_bytes(b)?;
        Ok(zts)
    }

    /// Like [`ZenonTokenStandard::from_bytes`] but panics on invalid length (`types.BytesToZTSPanic`).
    pub fn from_bytes_panic(b: &[u8]) -> Self {
        Self::from_bytes(b).expect("invalid ZTS bytes")
    }

    /// Overwrites `self` with `b` if `b.len() == 10`; otherwise leaves `self` unchanged and errors.
    pub fn set_bytes(&mut self, b: &[u8]) -> Result<(), TypeError> {
        if b.len() != ZENON_TOKEN_STANDARD_SIZE {
            return Err(TypeError::InvalidZtsSize(b.len()));
        }
        self.0.copy_from_slice(b);
        Ok(())
    }

    /// Decodes a BIP-173 Bech32 token standard string (`zts1...`; `types.ParseZTS`).
    pub fn parse<S: AsRef<[u8]> + ?Sized>(zts_str: &S) -> Result<Self, TypeError> {
        let (hrp, data) = parse_bech32(zts_str)?;
        if hrp != ZTS_PREFIX {
            return Err(TypeError::InvalidZtsPrefix(hrp));
        }
        Self::from_bytes(&data)
    }

    /// Like [`ZenonTokenStandard::parse`] but panics on invalid input (`types.ParseZTSPanic`).
    pub fn parse_panic(zts_str: &str) -> Self {
        Self::parse(zts_str).unwrap_or_else(|e| panic!("failed to parse {zts_str}; reason {e}"))
    }

    /// Returns the raw 10-byte array reference.
    #[inline]
    pub const fn as_bytes(&self) -> &[u8; ZENON_TOKEN_STANDARD_SIZE] {
        &self.0
    }

    /// Returns the raw 10 bytes as a slice.
    #[inline]
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// Reports whether this token standard equals [`ZenonTokenStandard::ZERO`].
    #[inline]
    pub fn is_zero(&self) -> bool {
        *self == Self::ZERO
    }
}

impl fmt::Display for ZenonTokenStandard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let encoded = format_bech32(ZTS_PREFIX, &self.0)
            .expect("valid HRP and 10-byte payload always encodes to Bech32");
        f.write_str(&encoded)
    }
}

impl fmt::Debug for ZenonTokenStandard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for ZenonTokenStandard {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl AsRef<[u8]> for ZenonTokenStandard {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl From<[u8; ZENON_TOKEN_STANDARD_SIZE]> for ZenonTokenStandard {
    fn from(bytes: [u8; ZENON_TOKEN_STANDARD_SIZE]) -> Self {
        Self(bytes)
    }
}

impl Serialize for ZenonTokenStandard {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ZenonTokenStandard {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Match Go `encoding/json`: `null` into a non-pointer `ZenonTokenStandard` is a no-op
        // (zero ZTS), while `Option<ZenonTokenStandard>` intercepts `null` as `None`.
        match Option::<String>::deserialize(deserializer)? {
            None => Ok(Self::ZERO),
            Some(s) => Self::parse(&s).map_err(serde::de::Error::custom),
        }
    }
}

impl ZenonTokenStandard {
    /// Encodes this 10-byte ZTS as an RLP byte string (`0x8a || bytes[10]`).
    #[inline]
    pub fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_bytes(&self.0, out);
    }

    /// Returns the exact RLP-encoded byte length (`11`).
    #[inline]
    #[must_use]
    pub const fn rlp_encoded_len(&self) -> usize {
        rlp::bytes_encoded_len(&self.0)
    }

    /// Decodes a 10-byte ZTS from an RLP byte string.
    #[inline]
    pub fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        Ok(Self(rlp::decode_fixed_bytes::<ZENON_TOKEN_STANDARD_SIZE>(
            buf,
        )?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex::decode_hex;

    #[test]
    fn test_zts_bech32() {
        let pp_bytes = decode_hex("b520b446d56ef2c4a1cb").unwrap();
        let pp_zts = ZenonTokenStandard::from_bytes_panic(&pp_bytes);

        assert_eq!(
            format_bech32("zts", ZNN_TOKEN_STANDARD.bytes()).unwrap(),
            "zts1znnxxxxxxxxxxxxx9z4ulx"
        );
        assert_eq!(
            ZERO_TOKEN_STANDARD.to_string(),
            "zts1qqqqqqqqqqqqqqqqtq587y"
        );
        assert_eq!(ZNN_TOKEN_STANDARD.to_string(), "zts1znnxxxxxxxxxxxxx9z4ulx");
        assert_eq!(QSR_TOKEN_STANDARD.to_string(), "zts1qsrxxxxxxxxxxxxxmrhjll");
        assert_eq!(pp_zts.to_string(), "zts1k5stg3k4dmevfgwtgmg36u");

        assert_eq!(
            ZenonTokenStandard::parse("zts1znnxxxxxxxxxxxxx9z4ulx").unwrap(),
            ZNN_TOKEN_STANDARD
        );
        assert_eq!(
            ZenonTokenStandard::parse("zts1qsrxxxxxxxxxxxxxmrhjll").unwrap(),
            QSR_TOKEN_STANDARD
        );
    }
}
