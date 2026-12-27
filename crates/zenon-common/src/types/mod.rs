//! Foundational identity, wire, and consensus types for the Network of Momentum.
//!
//! 1:1 port of Go `common/types/`.

pub mod account_header;
pub mod address;
pub mod base_plasma;
pub mod bech32;
pub mod hash;
pub mod hash_height;
pub mod pillar_delegation;
pub mod proto;
pub mod spork;
pub mod tokenstandard;

pub use account_header::{de_proto_account_header, deserialize_account_header, AccountHeader};
pub use address::{
    de_proto_address, is_embedded_address, pub_key_to_address, Address, ACCELERATOR_CONTRACT,
    ADDRESS_CORE_SIZE, ADDRESS_PREFIX, ADDRESS_SIZE, BRIDGE_CONTRACT, COMMUNITY_SPORK_ADDRESS,
    CONTRACT_ADDR_BYTE, EMBEDDED_CONTRACTS, EMBEDDED_W_UPDATE, HTLC_CONTRACT, LIQUIDITY_CONTRACT,
    PILLAR_CONTRACT, PLASMA_CONTRACT, PTLC_CONTRACT, SENTINEL_CONTRACT, SPORK_CONTRACT,
    STAKE_CONTRACT, SWAP_CONTRACT, TOKEN_CONTRACT, USER_ADDR_BYTE, ZERO_ADDRESS,
};
pub use base_plasma::BasePlasma;
pub use hash::{de_proto_hash, new_hash, Hash, HASH_SIZE, ZERO_HASH};
pub use hash_height::{
    de_proto_hash_height, deserialize_hash_height, HashHeight, ZERO_HASH_HEIGHT,
};
pub use pillar_delegation::{
    cmp_pillar_delegation_by_weight, sort_pd_by_weight, sort_pdd_by_weight, to_pillar_delegation,
    PillarDelegation, PillarDelegationDetail,
};
pub use proto::{AccountHeaderProto, AddressProto, HashHeightProto, HashProto};
pub use spork::{
    default_implemented_sporks_map, ImplementedSpork, ACCELERATOR_SPORK, ALL_IMPLEMENTED_SPORKS,
    BRIDGE_AND_LIQUIDITY_SPORK, DYNAMIC_PLASMA_SPORK, EMBEDDED_REFUND_SPORK,
    EPOCH_REWARD_TERMS_SPORK, HTLC_SPORK, LIBP2P_SPORK, PTLC_SPORK,
};
pub use tokenstandard::{
    ZenonTokenStandard, QSR_TOKEN_STANDARD, ZENON_TOKEN_STANDARD_SIZE, ZERO_TOKEN_STANDARD,
    ZNN_TOKEN_STANDARD, ZTS_PREFIX,
};

/// Errors returned by parsing or deserializing foundational NoM types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeError {
    InvalidHashSize(usize),
    InvalidHexHashSize(usize),
    InvalidHex(String),
    InvalidAddressSize(usize),
    InvalidAddressPrefix(String),
    InvalidZtsSize(usize),
    InvalidZtsPrefix(String),
    Bech32(String),
    DeProtoNil(String),
    DeProtoWrongSize {
        kind: &'static str,
        expected: usize,
        got: usize,
    },
    InvalidAccountHeaderAddress(Box<TypeError>),
    Protobuf(String),
}

impl std::fmt::Display for TypeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidHashSize(n) => write!(f, "error hash size {n}"),
            // What parsing a hash, an address or a token standard reports: go-zenon-v1's texts,
            // which its RPC server passes on to clients.
            Self::InvalidHexHashSize(_) | Self::InvalidHex(_) => {
                f.write_str("types: invalid 64-character hex hash")
            }
            Self::InvalidAddressSize(_) => f.write_str("types: invalid address byte length"),
            Self::InvalidAddressPrefix(_) => f.write_str("types: invalid address Bech32 HRP"),
            Self::InvalidZtsSize(_) => f.write_str("types: invalid token standard byte length"),
            Self::InvalidZtsPrefix(_) => f.write_str("types: invalid token standard Bech32 HRP"),
            Self::Bech32(s) => f.write_str(s),
            Self::DeProtoNil(s) => write!(f, "invalid DeProto - nil {s} proto"),
            Self::DeProtoWrongSize {
                kind,
                expected,
                got,
            } => write!(
                f,
                "invalid DeProto - wanted {kind} size {expected} but got {got}"
            ),
            Self::InvalidAccountHeaderAddress(e) => write!(f, "invalid address: {e}"),
            Self::Protobuf(s) => write!(f, "protobuf decode error: {s}"),
        }
    }
}

impl std::error::Error for TypeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidAccountHeaderAddress(e) => Some(e.as_ref()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod json_tests {
    use serde::{Deserialize, Serialize};

    use super::*;
    use crate::errors::{expect_json, to_tab_indented_json};

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[allow(non_snake_case)]
    struct ComplexStruct {
        AH1: AccountHeader,
        AH2: Option<AccountHeader>,
        AH3: Option<AccountHeader>,

        A1: Address,
        A2: Option<Address>,
        A3: Option<Address>,

        H1: Hash,
        H2: Option<Hash>,
        H3: Option<Hash>,

        HH1: HashHeight,
        HH2: Option<HashHeight>,
        HH3: Option<HashHeight>,

        ZTS1: ZenonTokenStandard,
        ZTS2: Option<ZenonTokenStandard>,
        ZTS3: Option<ZenonTokenStandard>,
    }

    const EXPECTED_JSON: &str = r#"{
	"AH1": {
		"address": "z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt",
		"hash": "1dbd7d0b561a41d23c2a469ad42fbd70d5438bae826f6fd607413190c37c363b",
		"height": 10
	},
	"AH2": {
		"address": "z1qqmqp40duzvtxvg7dwxph7724mq63t3mru297p",
		"hash": "6cddb367afbd583bb48f9bbd7d5ba3b1d0738b4881b1cddd38169526d8158137",
		"height": 20
	},
	"AH3": null,
	"A1": "z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt",
	"A2": "z1qqmqp40duzvtxvg7dwxph7724mq63t3mru297p",
	"A3": null,
	"H1": "1dbd7d0b561a41d23c2a469ad42fbd70d5438bae826f6fd607413190c37c363b",
	"H2": "6cddb367afbd583bb48f9bbd7d5ba3b1d0738b4881b1cddd38169526d8158137",
	"H3": null,
	"HH1": {
		"hash": "1dbd7d0b561a41d23c2a469ad42fbd70d5438bae826f6fd607413190c37c363b",
		"height": 1
	},
	"HH2": {
		"hash": "6cddb367afbd583bb48f9bbd7d5ba3b1d0738b4881b1cddd38169526d8158137",
		"height": 2
	},
	"HH3": null,
	"ZTS1": "zts1znnxxxxxxxxxxxxx9z4ulx",
	"ZTS2": "zts1qsrxxxxxxxxxxxxxmrhjll",
	"ZTS3": null
}"#;

    #[test]
    fn test_json_serialization_and_deserialization() {
        let address1 = Address::parse_panic("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt");
        let address2 = Address::parse_panic("z1qqmqp40duzvtxvg7dwxph7724mq63t3mru297p");
        let zts1 = ZenonTokenStandard::parse_panic("zts1znnxxxxxxxxxxxxx9z4ulx");
        let zts2 = ZenonTokenStandard::parse_panic("zts1qsrxxxxxxxxxxxxxmrhjll");
        let hash1 = Hash::from_hex_panic(
            "1dbd7d0b561a41d23c2a469ad42fbd70d5438bae826f6fd607413190c37c363b",
        );
        let hash2 = Hash::from_hex_panic(
            "6cddb367afbd583bb48f9bbd7d5ba3b1d0738b4881b1cddd38169526d8158137",
        );

        let c = ComplexStruct {
            AH1: AccountHeader::new(address1, HashHeight::new(hash1, 10)),
            AH2: Some(AccountHeader::new(address2, HashHeight::new(hash2, 20))),
            AH3: None,
            A1: address1,
            A2: Some(address2),
            A3: None,
            H1: hash1,
            H2: Some(hash2),
            H3: None,
            HH1: HashHeight::new(hash1, 1),
            HH2: Some(HashHeight::new(hash2, 2)),
            HH3: None,
            ZTS1: zts1,
            ZTS2: Some(zts2),
            ZTS3: None,
        };

        expect_json(&c, EXPECTED_JSON);

        let parsed: ComplexStruct = serde_json::from_str(EXPECTED_JSON).unwrap();
        assert_eq!(parsed, c);
        assert_eq!(to_tab_indented_json(&parsed).unwrap(), EXPECTED_JSON);
    }

    #[test]
    fn test_go_json_null_noop_and_hash_height_case_insensitive() {
        // L1: JSON `null` into non-Option Address/Hash/ZTS/HashHeight is a no-op (zero value),
        // while Option<T> decodes `null` as None.
        assert_eq!(
            serde_json::from_str::<Address>("null").unwrap(),
            Address::ZERO
        );
        assert_eq!(
            serde_json::from_str::<Option<Address>>("null").unwrap(),
            None
        );
        assert_eq!(serde_json::from_str::<Hash>("null").unwrap(), Hash::ZERO);
        assert_eq!(serde_json::from_str::<Option<Hash>>("null").unwrap(), None);
        assert_eq!(
            serde_json::from_str::<ZenonTokenStandard>("null").unwrap(),
            ZenonTokenStandard::ZERO
        );
        assert_eq!(
            serde_json::from_str::<Option<ZenonTokenStandard>>("null").unwrap(),
            None
        );
        assert_eq!(
            serde_json::from_str::<HashHeight>("null").unwrap(),
            HashHeight::ZERO
        );
        assert_eq!(
            serde_json::from_str::<Option<HashHeight>>("null").unwrap(),
            None
        );

        // HashHeight: missing fields default to zero; case-insensitive field names; unknown fields ignored.
        let h = Hash::from_hex_panic(
            "1dbd7d0b561a41d23c2a469ad42fbd70d5438bae826f6fd607413190c37c363b",
        );
        assert_eq!(
            serde_json::from_str::<HashHeight>("{}").unwrap(),
            HashHeight::ZERO
        );
        assert_eq!(
            serde_json::from_str::<HashHeight>(r#"{"Height": 7}"#).unwrap(),
            HashHeight::new(Hash::ZERO, 7)
        );
        assert_eq!(
            serde_json::from_str::<HashHeight>(&format!(
                r#"{{"HASH":"{h}","HEIGHT":99,"ignored":true}}"#
            ))
            .unwrap(),
            HashHeight::new(h, 99)
        );
        assert_eq!(
            serde_json::from_str::<HashHeight>(r#"{"hash":null,"height":null}"#).unwrap(),
            HashHeight::ZERO
        );
    }
}
