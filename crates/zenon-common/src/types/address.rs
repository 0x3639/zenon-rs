//! 20-byte Bech32 (`z1...`) `Address` type, embedded contract constants, and Protobuf/RLP/JSON codecs.
//!
//! 1:1 port of Go `common/types/address.go`, `address_test.go`, and `address_deproto_test.go`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::crypto;
use crate::rlp::{self, RlpError};

use super::bech32::{format_bech32, parse_bech32};
use super::proto::AddressProto;
use super::TypeError;

/// Bech32 human-readable part of every Zenon address (`"z"` -> `"z1..."`).
pub const ADDRESS_PREFIX: &str = "z";
/// Byte length of the address core following the class byte.
pub const ADDRESS_CORE_SIZE: usize = 19;
/// Raw byte length of an [`Address`] (`1 + 19 = 20`).
pub const ADDRESS_SIZE: usize = 1 + ADDRESS_CORE_SIZE;

/// Class byte of user (key-pair backed) addresses.
pub const USER_ADDR_BYTE: u8 = 0;
/// Class byte of embedded-contract addresses.
pub const CONTRACT_ADDR_BYTE: u8 = 1;

/// 20-byte Network of Momentum account address.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Address(pub [u8; ADDRESS_SIZE]);

/// All-zero `Address` sentinel (`z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f`).
pub const ZERO_ADDRESS: Address = Address([0u8; ADDRESS_SIZE]);

/// Embedded contract address: Pillar (`z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg`).
pub const PILLAR_CONTRACT: Address = Address([
    0x01, 0xb3, 0xb6, 0xe5, 0xad, 0xcb, 0x4c, 0x12, 0x7f, 0xfd, 0x19, 0x8c, 0x63, 0x18, 0xc6, 0x31,
    0x8c, 0x63, 0x18, 0xc6,
]);
/// Embedded contract address: Plasma (`z1qxemdeddedxplasmaxxxxxxxxxxxxxxxxsctrp`).
pub const PLASMA_CONTRACT: Address = Address([
    0x01, 0xb3, 0xb6, 0xe5, 0xad, 0xcb, 0x4c, 0x1f, 0xf6, 0x1b, 0xe9, 0x8c, 0x63, 0x18, 0xc6, 0x31,
    0x8c, 0x63, 0x18, 0xc6,
]);
/// Embedded contract address: Stake (`z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62`).
pub const STAKE_CONTRACT: Address = Address([
    0x01, 0xb3, 0xb6, 0xe5, 0xad, 0xcb, 0x4d, 0x05, 0xf6, 0xd9, 0x31, 0x8c, 0x63, 0x18, 0xc6, 0x31,
    0x8c, 0x63, 0x18, 0xc6,
]);
/// Embedded contract address: Spork (`z1qxemdeddedxsp0rkxxxxxxxxxxxxxxxx956u48`).
pub const SPORK_CONTRACT: Address = Address([
    0x01, 0xb3, 0xb6, 0xe5, 0xad, 0xcb, 0x4d, 0x00, 0xbc, 0x76, 0x31, 0x8c, 0x63, 0x18, 0xc6, 0x31,
    0x8c, 0x63, 0x18, 0xc6,
]);
/// Embedded contract address: Token (`z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0`).
pub const TOKEN_CONTRACT: Address = Address([
    0x01, 0xb3, 0xb6, 0xe5, 0xad, 0xcb, 0x4c, 0xb7, 0xdb, 0x33, 0x31, 0x8c, 0x63, 0x18, 0xc6, 0x31,
    0x8c, 0x63, 0x18, 0xc6,
]);
/// Embedded contract address: Sentinel (`z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r`).
pub const SENTINEL_CONTRACT: Address = Address([
    0x01, 0xb3, 0xb6, 0xe5, 0xad, 0xcb, 0x4d, 0x0c, 0xcd, 0x64, 0x9e, 0x7e, 0x63, 0x18, 0xc6, 0x31,
    0x8c, 0x63, 0x18, 0xc6,
]);
/// Embedded contract address: Swap (`z1qxemdeddedxswapxxxxxxxxxxxxxxxxxxl4yww`).
pub const SWAP_CONTRACT: Address = Address([
    0x01, 0xb3, 0xb6, 0xe5, 0xad, 0xcb, 0x4d, 0x07, 0x74, 0x26, 0x31, 0x8c, 0x63, 0x18, 0xc6, 0x31,
    0x8c, 0x63, 0x18, 0xc6,
]);
/// Embedded contract address: Liquidity (`z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae`).
pub const LIQUIDITY_CONTRACT: Address = Address([
    0x01, 0xb3, 0xb6, 0xe5, 0xad, 0xcb, 0x4d, 0xf2, 0x03, 0x84, 0x69, 0x16, 0x43, 0x18, 0xc6, 0x31,
    0x8c, 0x63, 0x18, 0xc6,
]);
/// Embedded contract address: Accelerator (`z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22`).
pub const ACCELERATOR_CONTRACT: Address = Address([
    0x01, 0xb3, 0xb6, 0xe5, 0xad, 0xcb, 0x4d, 0xdc, 0x63, 0x3f, 0xc8, 0xfa, 0xb7, 0x8c, 0xc6, 0x31,
    0x8c, 0x63, 0x18, 0xc6,
]);
/// Embedded contract address: HTLC (`z1qxemdeddedxhtlcxxxxxxxxxxxxxxxxxygecvw`).
pub const HTLC_CONTRACT: Address = Address([
    0x01, 0xb3, 0xb6, 0xe5, 0xad, 0xcb, 0x4d, 0x75, 0xff, 0x06, 0x31, 0x8c, 0x63, 0x18, 0xc6, 0x31,
    0x8c, 0x63, 0x18, 0xc6,
]);
/// Embedded contract address: PTLC (`z1qxemdeddedxptlcxxxxxxxxxxxxxxxxx6lqady`).
pub const PTLC_CONTRACT: Address = Address([
    0x01, 0xb3, 0xb6, 0xe5, 0xad, 0xcb, 0x4c, 0x15, 0xff, 0x06, 0x31, 0x8c, 0x63, 0x18, 0xc6, 0x31,
    0x8c, 0x63, 0x18, 0xc6,
]);
/// Embedded contract address: Bridge (`z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d`).
pub const BRIDGE_CONTRACT: Address = Address([
    0x01, 0xb3, 0xb6, 0xe5, 0xad, 0xcb, 0x4c, 0xd1, 0x91, 0xa8, 0xc9, 0x8c, 0x63, 0x18, 0xc6, 0x31,
    0x8c, 0x63, 0x18, 0xc6,
]);

/// All 12 embedded contract addresses in Go's exact `EmbeddedContracts` order.
pub const EMBEDDED_CONTRACTS: [Address; 12] = [
    PLASMA_CONTRACT,
    PILLAR_CONTRACT,
    TOKEN_CONTRACT,
    SENTINEL_CONTRACT,
    SWAP_CONTRACT,
    STAKE_CONTRACT,
    SPORK_CONTRACT,
    LIQUIDITY_CONTRACT,
    ACCELERATOR_CONTRACT,
    HTLC_CONTRACT,
    PTLC_CONTRACT,
    BRIDGE_CONTRACT,
];

/// Embedded contracts exposing a periodic `Update` method, in Go's exact `EmbeddedWUpdate` order.
pub const EMBEDDED_W_UPDATE: [Address; 5] = [
    PILLAR_CONTRACT,
    STAKE_CONTRACT,
    SENTINEL_CONTRACT,
    LIQUIDITY_CONTRACT,
    ACCELERATOR_CONTRACT,
];

/// Community spork address (`z1qqvwzz2xq7q5gwk6uhcddgrpxlfcyzc8rsu82s`).
pub const COMMUNITY_SPORK_ADDRESS: Address = Address([
    0x00, 0x18, 0xe1, 0x09, 0x46, 0x07, 0x81, 0x44, 0x3a, 0xda, 0xe5, 0xf0, 0xd6, 0xa0, 0x61, 0x37,
    0xd3, 0x82, 0x0b, 0x07,
]);

/// Reports whether `addr` has the embedded-contract class byte (`0x01`).
#[inline]
pub const fn is_embedded_address(addr: Address) -> bool {
    addr.0[0] == CONTRACT_ADDR_BYTE
}

/// Derives the user [`Address`] from an Ed25519 public key:
/// `[0x00] || SHA3_256(pub_key)[0..19]` (`types.PubKeyToAddress`).
pub fn pub_key_to_address(pub_key: &[u8]) -> Address {
    let digest = crypto::hash_bytes(pub_key);
    let mut raw = [0u8; ADDRESS_SIZE];
    raw[0] = USER_ADDR_BYTE;
    raw[1..].copy_from_slice(&digest[..ADDRESS_CORE_SIZE]);
    Address(raw)
}

impl Address {
    /// All-zero `Address` sentinel.
    pub const ZERO: Address = ZERO_ADDRESS;

    /// Builds an `Address` from exactly 20 raw bytes (`types.BytesToAddress`).
    pub fn from_bytes(b: &[u8]) -> Result<Self, TypeError> {
        let mut a = Self::ZERO;
        a.set_bytes(b)?;
        Ok(a)
    }

    /// Overwrites `self` with `b` if `b.len() == 20`; otherwise leaves `self` unchanged and errors.
    pub fn set_bytes(&mut self, b: &[u8]) -> Result<(), TypeError> {
        if b.len() != ADDRESS_SIZE {
            return Err(TypeError::InvalidAddressSize(b.len()));
        }
        self.0.copy_from_slice(b);
        Ok(())
    }

    /// Decodes a BIP-173 Bech32 address string (`z1...`; `types.ParseAddress`).
    pub fn parse(addr_str: &str) -> Result<Self, TypeError> {
        let (hrp, bytes) = parse_bech32(addr_str)?;
        if hrp != ADDRESS_PREFIX {
            return Err(TypeError::InvalidAddressPrefix(hrp));
        }
        Self::from_bytes(&bytes)
    }

    /// Like [`Address::parse`] but panics on invalid input (`types.ParseAddressPanic`).
    pub fn parse_panic(addr_str: &str) -> Self {
        Self::parse(addr_str).expect("invalid Zenon address")
    }

    /// Returns the raw 20-byte array reference.
    #[inline]
    pub const fn as_bytes(&self) -> &[u8; ADDRESS_SIZE] {
        &self.0
    }

    /// Returns the raw 20 bytes as a slice.
    #[inline]
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// Reports whether this address equals [`Address::ZERO`].
    #[inline]
    pub fn is_zero(&self) -> bool {
        *self == Self::ZERO
    }

    /// Reports whether this address has the embedded-contract class byte (`0x01`).
    #[inline]
    pub const fn is_embedded(&self) -> bool {
        is_embedded_address(*self)
    }

    /// Converts to [`AddressProto`].
    pub fn to_proto(&self) -> AddressProto {
        AddressProto {
            address: self.0.to_vec(),
        }
    }

    /// Decodes from `Option<&AddressProto>` (`types.DeProtoAddress`).
    pub fn from_proto(pb: Option<&AddressProto>) -> Result<Self, TypeError> {
        let Some(pb) = pb else {
            return Err(TypeError::DeProtoNil("address".to_string()));
        };
        if pb.address.len() != ADDRESS_SIZE {
            return Err(TypeError::DeProtoWrongSize {
                kind: "address",
                expected: ADDRESS_SIZE,
                got: pb.address.len(),
            });
        }
        let mut out = [0u8; ADDRESS_SIZE];
        out.copy_from_slice(&pb.address);
        Ok(Self(out))
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let encoded = format_bech32(ADDRESS_PREFIX, &self.0)
            .expect("valid HRP and 20-byte payload always encodes to Bech32");
        f.write_str(&encoded)
    }
}

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for Address {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl AsRef<[u8]> for Address {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl From<[u8; ADDRESS_SIZE]> for Address {
    fn from(bytes: [u8; ADDRESS_SIZE]) -> Self {
        Self(bytes)
    }
}

impl Serialize for Address {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Address {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Match Go `encoding/json`: `null` into a non-pointer `Address` is a no-op (zero address),
        // while `Option<Address>` intercepts `null` as `None` before calling this impl.
        match Option::<String>::deserialize(deserializer)? {
            None => Ok(Self::ZERO),
            Some(s) => Self::parse(&s).map_err(serde::de::Error::custom),
        }
    }
}

impl Address {
    /// Encodes this 20-byte address as an RLP byte string (`0x94 || bytes[20]`).
    #[inline]
    pub fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_bytes(&self.0, out);
    }

    /// Returns the exact RLP-encoded byte length (`21`).
    #[inline]
    #[must_use]
    pub const fn rlp_encoded_len(&self) -> usize {
        rlp::bytes_encoded_len(&self.0)
    }

    /// Decodes a 20-byte address from an RLP byte string.
    #[inline]
    pub fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        Ok(Self(rlp::decode_fixed_bytes::<ADDRESS_SIZE>(buf)?))
    }
}

/// Convenience free function matching Go `types.DeProtoAddress`.
#[inline]
pub fn de_proto_address(pb: Option<&AddressProto>) -> Result<Address, TypeError> {
    Address::from_proto(pb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_address() {
        assert!(Address::parse("qwertyiou").is_err());
        // changed letters => wrong checksum
        assert!(Address::parse("z1qqeurma4yh0d5wd3ysluzc30gxp63cwvuqz076").is_err());
        // changed checksum
        assert!(Address::parse("z1qqeu4amryh0d5wd3ysluzc30gxp63cwvuqz055").is_err());
        // changed length
        assert!(Address::parse("z1qqeu4amryh0d5wd33yysysluzc30gxp63cwvuqz076").is_err());
        // no hrp
        assert!(Address::parse("1qqzheltgher090k5ums7avs20uugsqa66e8zkhx").is_err());
        // no delimiter
        assert!(Address::parse("zzqzheltgher090k5ums7avs20uugsqa66e8zkhx").is_err());

        let user = Address::parse("z1qprpnyv6xmc4mu5d405jgxjqfd79ggf8fjdewr").unwrap();
        assert!(!is_embedded_address(user));

        let pillar = Address::parse(&PILLAR_CONTRACT.to_string()).unwrap();
        assert!(is_embedded_address(pillar));
        assert_eq!(pillar, PILLAR_CONTRACT);
    }

    #[test]
    fn test_pub_key_to_address() {
        let public_key_bytes: [u8; 32] = [
            233, 58, 2, 195, 155, 8, 2, 46, 13, 5, 226, 101, 53, 104, 117, 74, 104, 122, 37, 184,
            121, 65, 147, 88, 241, 163, 160, 40, 41, 165, 29, 62,
        ];
        assert_eq!(
            pub_key_to_address(&public_key_bytes).to_string(),
            "z1qry3r6n4adzwlyqrm6e2s8hz4kff9uzmkqjnqy"
        );
        assert_eq!(
            pub_key_to_address(&public_key_bytes[1..]).to_string(),
            "z1qpg720fhchs4rud5v6zk4w6ch35yjvmyr7hee8"
        );
        assert_eq!(
            pub_key_to_address(&[]).to_string(),
            "z1qznll3hchu0dwej3c9r4dgrp6e30tq8l7qv2em"
        );
    }

    #[test]
    fn test_embedded_constants_match_bech32_strings() {
        let specs = [
            (PILLAR_CONTRACT, "z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg"),
            (PLASMA_CONTRACT, "z1qxemdeddedxplasmaxxxxxxxxxxxxxxxxsctrp"),
            (STAKE_CONTRACT, "z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62"),
            (SPORK_CONTRACT, "z1qxemdeddedxsp0rkxxxxxxxxxxxxxxxx956u48"),
            (TOKEN_CONTRACT, "z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0"),
            (
                SENTINEL_CONTRACT,
                "z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r",
            ),
            (SWAP_CONTRACT, "z1qxemdeddedxswapxxxxxxxxxxxxxxxxxxl4yww"),
            (
                LIQUIDITY_CONTRACT,
                "z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae",
            ),
            (
                ACCELERATOR_CONTRACT,
                "z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22",
            ),
            (HTLC_CONTRACT, "z1qxemdeddedxhtlcxxxxxxxxxxxxxxxxxygecvw"),
            (PTLC_CONTRACT, "z1qxemdeddedxptlcxxxxxxxxxxxxxxxxx6lqady"),
            (BRIDGE_CONTRACT, "z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d"),
        ];
        for (addr, bech) in specs {
            assert_eq!(addr.to_string(), bech);
            assert_eq!(Address::parse(bech).unwrap(), addr);
            assert!(addr.is_embedded());
        }
        assert_eq!(
            COMMUNITY_SPORK_ADDRESS.to_string(),
            "z1qqvwzz2xq7q5gwk6uhcddgrpxlfcyzc8rsu82s"
        );
        assert!(!COMMUNITY_SPORK_ADDRESS.is_embedded());
    }

    #[test]
    fn test_de_proto_address_errors() {
        assert_eq!(
            de_proto_address(None).unwrap_err().to_string(),
            "invalid DeProto - nil address proto"
        );
        let pb = AddressProto {
            address: vec![1, 2, 3, 4, 5],
        };
        assert_eq!(
            de_proto_address(Some(&pb)).unwrap_err().to_string(),
            "invalid DeProto - wanted address size 20 but got 5"
        );
    }
}
