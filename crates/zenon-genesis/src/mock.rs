//! Deterministic mock genesis configuration and pure-L0 test key fixtures.
//!
//! 1:1 port of Go `chain/genesis/mock/embedded_genesis.go` without any `zenon-wallet` dependency.
//!
//! Provides `EMBEDDED_GENESIS` on `ChainIdentifier = 100` with three registered pillars,
//! pre-fused plasma for eight pillar keys plus the spork key and five users, ZNN/QSR token
//! definitions mirroring Alphanet, one legacy swap entry, and funded balances for `PILLAR1..=PILLAR8`,
//! `SPORK`, and `USER1..=USER5` (`USER6..=USER10` hold no genesis balance).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::LazyLock;

use zenon_abi::abi::GoString;
use zenon_abi::constants::PILLAR_STAKE_AMOUNT;
use zenon_abi::definition::{DelegationInfo, LegacyPillarEntry, LEGACY_PILLAR_TYPE};
use zenon_common::crypto::{
    ed25519_pubkey_to_address, ed25519_public_key, ed25519_sign, ed25519_verify,
};
use zenon_common::encoding::base64::encode_base64;
use zenon_common::encoding::hex::decode_hex;
use zenon_common::math::WireInt;
use zenon_common::types::{
    Address, Hash, ZenonTokenStandard, PILLAR_CONTRACT, PLASMA_CONTRACT, QSR_TOKEN_STANDARD,
    STAKE_CONTRACT, ZNN_TOKEN_STANDARD,
};

use crate::config::{
    GenesisBlockConfig, GenesisBlocksConfig, GenesisConfig, GenesisFusionInfo, GenesisPillarInfo,
    GenesisSwapAssets, GenesisTokenInfo, PillarContractConfig, PlasmaContractConfig,
    SwapContractConfig, TokenContractConfig,
};

/// Pure-L0 Ed25519 keypair matching Go `wallet.KeyPair`'s exact 64-byte `seed || pubkey` private
/// key layout and derived Zenon user [`Address`].
#[derive(Clone, PartialEq, Eq)]
pub struct MockKeyPair {
    pub private: [u8; 64],
    pub public: [u8; 32],
    pub address: Address,
}

impl fmt::Debug for MockKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MockKeyPair")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

impl MockKeyPair {
    /// Builds a [`MockKeyPair`] from a 32-byte Ed25519 seed.
    #[must_use]
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let public = ed25519_public_key(&seed);
        let address = ed25519_pubkey_to_address(&public);
        let mut private = [0u8; 64];
        private[..32].copy_from_slice(&seed);
        private[32..].copy_from_slice(&public);
        Self {
            private,
            public,
            address,
        }
    }

    fn from_seed_hex(hex_str: &str) -> Self {
        let bytes = must_decode_hex(hex_str);
        let seed: [u8; 32] = bytes.try_into().expect("32-byte fixed Ed25519 seed");
        Self::from_seed(seed)
    }

    /// Returns the 32-byte Ed25519 seed.
    #[inline]
    #[must_use]
    pub fn seed(&self) -> [u8; 32] {
        let mut s = [0u8; 32];
        s.copy_from_slice(&self.private[..32]);
        s
    }

    /// Returns the 32-byte Ed25519 public key.
    #[inline]
    #[must_use]
    pub const fn public_bytes(&self) -> &[u8; 32] {
        &self.public
    }

    /// Returns the 64-byte Go-layout private key (`seed || pubkey`).
    #[inline]
    #[must_use]
    pub const fn private_bytes(&self) -> &[u8; 64] {
        &self.private
    }

    /// Returns the derived Zenon [`Address`].
    #[inline]
    #[must_use]
    pub const fn address(&self) -> Address {
        self.address
    }

    /// Signs `message` with Ed25519, returning the 64-byte RFC 8032 signature.
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        ed25519_sign(&self.seed(), message)
    }

    /// Verifies an Ed25519 `signature` over `message` under this key's public key.
    #[must_use]
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        ed25519_verify(&self.public, message, signature)
    }

    /// Produces `(signature, address, public_key)` matching `zenon_vm::SignFunc`.
    pub fn signer(&self, data: &[u8]) -> (Vec<u8>, Address, Vec<u8>) {
        (self.sign(data).to_vec(), self.address, self.public.to_vec())
    }
}

/// Sunday, September 9, 2001 01:46:40 UTC (`genesisTimestamp`).
pub const GENESIS_TIMESTAMP: i64 = 1_000_000_000;

/// One whole coin in base units (`10^8`); both ZNN and QSR use 8 decimals (`Zexp`).
pub const ZEXP: i64 = 100_000_000;

/// Key-id hash owning the genesis swap entry and legacy pillar entry (`Secp1KeyIdHex`).
pub const SECP1_KEY_ID_HEX: &str =
    "c955c2b650452d670179068995a51132463e2d13f7519d64ff283af99dd14b43";

/// Registered names of genesis pillars (1-3) and conventional names for remaining test pillars (4-8).
pub const PILLAR1_NAME: &str = "TEST-pillar-1";
pub const PILLAR2_NAME: &str = "TEST-pillar-cool";
pub const PILLAR3_NAME: &str = "TEST-pillar-znn";
pub const PILLAR4_NAME: &str = "TEST-pillar-wewe";
pub const PILLAR5_NAME: &str = "TEST-pillar-zumba";
pub const PILLAR6_NAME: &str = "TEST-pillar-6-quasar";
pub const PILLAR7_NAME: &str = "TEST-pillar-community-7";
pub const PILLAR8_NAME: &str = "TEST-pillar-eight-eclipse";

fn must_decode_hex(s: &str) -> Vec<u8> {
    let stripped = s.strip_prefix("0x").unwrap_or(s);
    decode_hex(stripped).expect("valid fixed hex constant")
}

/// First secp256k1 private key for swap/legacy-pillar tests (`Secp1PrvKey`).
pub static SECP1_PRV_KEY: LazyLock<Vec<u8>> = LazyLock::new(|| {
    must_decode_hex("0x7e412f0a36c21518519013a0f9b498f6bbd36b4c9861573e0662680d06cd2a40")
});

/// Base64-encoded uncompressed secp256k1 public key matching `SECP1_PRV_KEY` (`Secp1PubKeyB64`).
pub static SECP1_PUB_KEY_B64: LazyLock<String> = LazyLock::new(|| {
    let raw = must_decode_hex("0x047306c325fa7216723bee068c0f2ba1438217c22a0736df41434ac32ba38c04f55c8e3ef9be61377f191016df05ab0fcca8a0b9b505371101c460c59aeede6ab6");
    encode_base64(&raw)
});

/// Second secp256k1 private key for swap/legacy-pillar tests (`Secp2PrvKey`).
pub static SECP2_PRV_KEY: LazyLock<Vec<u8>> = LazyLock::new(|| {
    must_decode_hex("0xd7ef0ace1c32429605291c09fe4fb3c3dc7dde472e203b29c0911e199713c66e")
});

/// Base64-encoded uncompressed secp256k1 public key matching `SECP2_PRV_KEY` (`Secp2PubKeyB64`).
pub static SECP2_PUB_KEY_B64: LazyLock<String> = LazyLock::new(|| {
    let raw = must_decode_hex("0x047e21bcfbb9bba1da40e373922d8a14c19d11bd3b58eb0c2700f29655e389e70c9291e32d929b54ae6efc04ad3e3a82c1ebd8222ccc0e29ea1c4c3fb97f80f4fe");
    encode_base64(&raw)
});

// Exact SLIP-0010 (`m/44'/73404'/{index}'`) Ed25519 seeds derived from Go `mock/embedded_genesis.go`:
// - SPORK:  seed `0x01234567890123456789012345678900`, index 1
// - PILLAR: seed `0x01234567890123456789012345678901`, indices 1..=8
// - USER:   seed `0x01234567890123456789012345678902`, indices 1..=10

pub static SPORK: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("d6dc3b077657b62c776f9f6c801f49648844781356d1f2c428fde3e90be45203")
});

pub static PILLAR1: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("62b902336d3dfea8dff157cff2190c8cdefcc682e43fee3cddd0f55c05c9e0ce")
});
pub static PILLAR2: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("a63e9743960df337976493cb1206cbbf7a31a0373141dfb53214b8cacf8f1a8b")
});
pub static PILLAR3: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("9e3ea8804c77b22ea756f20688790dcc368d15e223a1d2d063686e26f39d6135")
});
pub static PILLAR4: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("70be6851d40b7a36a5971ca0b0eb4675d31ca9ab5a986213e65fcabd2306539c")
});
pub static PILLAR5: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("a1e02446f52258ce7af7ca4415305d7638d434ca50f81be9e473bb153fdbf981")
});
pub static PILLAR6: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("e7ee3a3d030f916a5f01365369a795c82ca8bc7e4d31e4258f897aece5559e41")
});
pub static PILLAR7: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("92db9ead1e0bb3fab9053e23d2a7658ffb3d9793178d1b81568fa2eeee12fc5c")
});
pub static PILLAR8: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("42ca747b3f6cbb85c71579db5805b445ee8343bf3d059677f9185604f05b7352")
});

pub static USER1: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("5128e60b486a18f68c66b85650758b28e6960cd66bacf8f445787983e39f780c")
});
pub static USER2: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("2b11f8d899cf434d2e79cd729f07af4945b6296125427f0e38e55c7343fd70d5")
});
pub static USER3: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("fea94cde13c6d0c6103af0d2f117f5dd45610387326406d91fdcbb12b1f434ca")
});
pub static USER4: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("dfffb0581ce75c3776b8885005086e418363596e3205e48cd85ebf702b31d1e4")
});
pub static USER5: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("fee7534e7bc025a22e9ae03ec97a10db762a4fc20927b941d60f8d83f66c9bb7")
});
pub static USER6: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("ced87733b18a6df4de4bba8eea1b01ba58c00afadb7ec56f2b5f8bbd095b8ab8")
});
pub static USER7: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("1fab880404a736ad6e1b7ae3bf125ca540b29469bee6773af83be92148872222")
});
pub static USER8: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("4b56e4d9abd455517d58c9649a0baf5c6733ac5a86fecac7fa3a9f33b6b046cf")
});
pub static USER9: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("aad3c9ebc009216595f9cf169f3dfdf20c5847455ec9a54897b307447a16a82b")
});
pub static USER10: LazyLock<MockKeyPair> = LazyLock::new(|| {
    MockKeyPair::from_seed_hex("a57cb21ce7e0d086459007e56c4b1afa6c4c29996dfcccc2e3ce76962479ec4f")
});

/// All eight pillar key pairs in order (`PillarKeys`).
pub static PILLAR_KEYS: LazyLock<Vec<MockKeyPair>> = LazyLock::new(|| {
    vec![
        PILLAR1.clone(),
        PILLAR2.clone(),
        PILLAR3.clone(),
        PILLAR4.clone(),
        PILLAR5.clone(),
        PILLAR6.clone(),
        PILLAR7.clone(),
        PILLAR8.clone(),
    ]
});

/// Every test identity — pillars, users, and the spork key (`AllKeyPairs`).
pub static ALL_KEY_PAIRS: LazyLock<Vec<MockKeyPair>> = LazyLock::new(|| {
    vec![
        PILLAR1.clone(),
        PILLAR2.clone(),
        PILLAR3.clone(),
        PILLAR4.clone(),
        PILLAR5.clone(),
        PILLAR6.clone(),
        PILLAR7.clone(),
        PILLAR8.clone(),
        USER1.clone(),
        USER2.clone(),
        USER3.clone(),
        USER4.clone(),
        USER5.clone(),
        USER6.clone(),
        USER7.clone(),
        USER8.clone(),
        USER9.clone(),
        USER10.clone(),
        SPORK.clone(),
    ]
});

fn balance_map(
    entries: &[(ZenonTokenStandard, i64)],
) -> BTreeMap<ZenonTokenStandard, Option<WireInt>> {
    entries
        .iter()
        .map(|&(zts, amt)| (zts, Some(WireInt::from_i64(amt))))
        .collect()
}

/// Deterministic mock [`GenesisConfig`] (`g.EmbeddedGenesis`, `ChainIdentifier = 100`).
pub static EMBEDDED_GENESIS: LazyLock<GenesisConfig> = LazyLock::new(|| GenesisConfig {
    chain_identifier: 100,
    extra_data: "This is the genesis config used for testing".to_owned(),
    genesis_timestamp_sec: GENESIS_TIMESTAMP,
    spork_address: Some(SPORK.address),
    pillar_config: Some(PillarContractConfig {
        pillars: vec![
            Some(GenesisPillarInfo {
                name: GoString::from(PILLAR1_NAME),
                block_producing_address: PILLAR1.address,
                stake_address: PILLAR1.address,
                reward_withdraw_address: PILLAR1.address,
                amount: Some(WireInt::from_u256(PILLAR_STAKE_AMOUNT)),
                registration_time: GENESIS_TIMESTAMP,
                revoke_time: 0,
                give_block_reward_percentage: 0,
                give_delegate_reward_percentage: 100,
                pillar_type: LEGACY_PILLAR_TYPE,
            }),
            Some(GenesisPillarInfo {
                name: GoString::from(PILLAR2_NAME),
                block_producing_address: PILLAR2.address,
                stake_address: PILLAR2.address,
                reward_withdraw_address: PILLAR2.address,
                amount: Some(WireInt::from_u256(PILLAR_STAKE_AMOUNT)),
                registration_time: GENESIS_TIMESTAMP,
                revoke_time: 0,
                give_block_reward_percentage: 0,
                give_delegate_reward_percentage: 100,
                pillar_type: LEGACY_PILLAR_TYPE,
            }),
            Some(GenesisPillarInfo {
                name: GoString::from(PILLAR3_NAME),
                block_producing_address: PILLAR3.address,
                stake_address: PILLAR3.address,
                reward_withdraw_address: PILLAR3.address,
                amount: Some(WireInt::from_u256(PILLAR_STAKE_AMOUNT)),
                registration_time: GENESIS_TIMESTAMP,
                revoke_time: 0,
                give_block_reward_percentage: 0,
                give_delegate_reward_percentage: 100,
                pillar_type: LEGACY_PILLAR_TYPE,
            }),
        ],
        delegations: vec![
            Some(DelegationInfo {
                name: GoString::from(PILLAR1_NAME),
                backer: PILLAR1.address,
            }),
            Some(DelegationInfo {
                name: GoString::from(PILLAR2_NAME),
                backer: PILLAR2.address,
            }),
            Some(DelegationInfo {
                name: GoString::from(PILLAR3_NAME),
                backer: PILLAR3.address,
            }),
            Some(DelegationInfo {
                name: GoString::from(PILLAR1_NAME),
                backer: USER1.address,
            }),
            Some(DelegationInfo {
                name: GoString::from(PILLAR1_NAME),
                backer: USER2.address,
            }),
            Some(DelegationInfo {
                name: GoString::from(PILLAR2_NAME),
                backer: USER3.address,
            }),
            Some(DelegationInfo {
                name: GoString::from(PILLAR3_NAME),
                backer: USER4.address,
            }),
            Some(DelegationInfo {
                name: GoString::from(PILLAR3_NAME),
                backer: USER5.address,
            }),
        ],
        legacy_entries: vec![Some(LegacyPillarEntry {
            key_id_hash: Hash::from_hex_panic(SECP1_KEY_ID_HEX),
            pillar_count: 3,
        })],
    }),
    token_config: Some(TokenContractConfig {
        tokens: vec![
            Some(GenesisTokenInfo {
                owner: PILLAR_CONTRACT,
                token_name: GoString::from("Zenon Coin"),
                token_symbol: GoString::from("ZNN"),
                token_domain: GoString::from("zenon.network"),
                total_supply: Some(WireInt::from_i64(19_500_000_000_000_i64)),
                max_supply: Some(WireInt::from_i64(4_611_686_018_427_387_903_i64)),
                decimals: 8,
                is_mintable: true,
                is_burnable: true,
                is_utility: true,
                token_standard: ZNN_TOKEN_STANDARD,
            }),
            Some(GenesisTokenInfo {
                owner: STAKE_CONTRACT,
                token_name: GoString::from("QuasarCoin"),
                token_symbol: GoString::from("QSR"),
                token_domain: GoString::from("zenon.network"),
                total_supply: Some(WireInt::from_i64(180_550_000_000_000_i64)),
                max_supply: Some(WireInt::from_i64(4_611_686_018_427_387_903_i64)),
                decimals: 8,
                is_mintable: true,
                is_burnable: true,
                is_utility: true,
                token_standard: QSR_TOKEN_STANDARD,
            }),
        ],
    }),
    plasma_config: Some(PlasmaContractConfig {
        fusions: vec![
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(WireInt::from_i64(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR1.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(WireInt::from_i64(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR2.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(WireInt::from_i64(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR3.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(WireInt::from_i64(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR4.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(WireInt::from_i64(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR5.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(WireInt::from_i64(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR6.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(WireInt::from_i64(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR7.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(WireInt::from_i64(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR8.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(WireInt::from_i64(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: SPORK.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::from_hex_panic(
                    "117613e734b6cb0fd7b7583f5b0e863a3f0c856cd32fa36f1b60b464d068c5a6",
                ),
                amount: Some(WireInt::from_i64(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: USER1.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER2.address,
                id: Hash::from_hex_panic(
                    "3d3179e499f839b47c60216b57f79e41264d408e2f21aa6f5462f25d5e094924",
                ),
                amount: Some(WireInt::from_i64(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: USER2.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER3.address,
                id: Hash::ZERO,
                amount: Some(WireInt::from_i64(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: USER3.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER4.address,
                id: Hash::ZERO,
                amount: Some(WireInt::from_i64(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: USER4.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER5.address,
                id: Hash::ZERO,
                amount: Some(WireInt::from_i64(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: USER5.address,
            }),
        ],
        variables: None,
    }),
    swap_config: Some(SwapContractConfig {
        entries: vec![Some(GenesisSwapAssets {
            key_id_hash: Hash::from_hex_panic(SECP1_KEY_ID_HEX),
            znn: Some(WireInt::from_i64(15_000 * ZEXP)),
            qsr: Some(WireInt::from_i64(150_000 * ZEXP)),
        })],
    }),
    spork_config: None,
    genesis_blocks: Some(GenesisBlocksConfig {
        blocks: vec![
            Some(GenesisBlockConfig {
                address: PILLAR_CONTRACT,
                balance_list: balance_map(&[(ZNN_TOKEN_STANDARD, 3 * 15_000 * ZEXP)]),
            }),
            Some(GenesisBlockConfig {
                address: PLASMA_CONTRACT,
                balance_list: balance_map(&[(QSR_TOKEN_STANDARD, 14 * 10_000 * ZEXP)]),
            }),
            Some(GenesisBlockConfig {
                address: PILLAR1.address,
                balance_list: balance_map(&[(ZNN_TOKEN_STANDARD, 1_000 * ZEXP)]),
            }),
            Some(GenesisBlockConfig {
                address: PILLAR2.address,
                balance_list: balance_map(&[(ZNN_TOKEN_STANDARD, 1_000 * ZEXP)]),
            }),
            Some(GenesisBlockConfig {
                address: PILLAR3.address,
                balance_list: balance_map(&[(ZNN_TOKEN_STANDARD, 1_000 * ZEXP)]),
            }),
            Some(GenesisBlockConfig {
                address: PILLAR4.address,
                balance_list: balance_map(&[
                    (ZNN_TOKEN_STANDARD, 16_000 * ZEXP),
                    (QSR_TOKEN_STANDARD, 200_000 * ZEXP),
                ]),
            }),
            Some(GenesisBlockConfig {
                address: PILLAR5.address,
                balance_list: balance_map(&[
                    (ZNN_TOKEN_STANDARD, 16_000 * ZEXP),
                    (QSR_TOKEN_STANDARD, 200_000 * ZEXP),
                ]),
            }),
            Some(GenesisBlockConfig {
                address: PILLAR6.address,
                balance_list: balance_map(&[
                    (ZNN_TOKEN_STANDARD, 16_000 * ZEXP),
                    (QSR_TOKEN_STANDARD, 200_000 * ZEXP),
                ]),
            }),
            Some(GenesisBlockConfig {
                address: PILLAR7.address,
                balance_list: balance_map(&[
                    (ZNN_TOKEN_STANDARD, 16_000 * ZEXP),
                    (QSR_TOKEN_STANDARD, 200_000 * ZEXP),
                ]),
            }),
            Some(GenesisBlockConfig {
                address: PILLAR8.address,
                balance_list: balance_map(&[
                    (ZNN_TOKEN_STANDARD, 16_000 * ZEXP),
                    (QSR_TOKEN_STANDARD, 200_000 * ZEXP),
                ]),
            }),
            Some(GenesisBlockConfig {
                address: USER1.address,
                balance_list: balance_map(&[
                    (ZNN_TOKEN_STANDARD, 12_000 * ZEXP),
                    (QSR_TOKEN_STANDARD, 120_000 * ZEXP),
                ]),
            }),
            Some(GenesisBlockConfig {
                address: USER2.address,
                balance_list: balance_map(&[
                    (ZNN_TOKEN_STANDARD, 8_000 * ZEXP),
                    (QSR_TOKEN_STANDARD, 80_000 * ZEXP),
                ]),
            }),
            Some(GenesisBlockConfig {
                address: USER3.address,
                balance_list: balance_map(&[
                    (ZNN_TOKEN_STANDARD, 1_000 * ZEXP),
                    (QSR_TOKEN_STANDARD, 10_000 * ZEXP),
                ]),
            }),
            Some(GenesisBlockConfig {
                address: USER4.address,
                balance_list: balance_map(&[
                    (ZNN_TOKEN_STANDARD, 500 * ZEXP),
                    (QSR_TOKEN_STANDARD, 500 * ZEXP),
                ]),
            }),
            Some(GenesisBlockConfig {
                address: USER5.address,
                balance_list: balance_map(&[
                    (ZNN_TOKEN_STANDARD, 500 * ZEXP),
                    (QSR_TOKEN_STANDARD, 5_000 * ZEXP),
                ]),
            }),
            Some(GenesisBlockConfig {
                address: SPORK.address,
                balance_list: balance_map(&[
                    (ZNN_TOKEN_STANDARD, 45_000 * ZEXP),
                    (QSR_TOKEN_STANDARD, 450_000 * ZEXP),
                ]),
            }),
        ],
    }),
});

/// Returns a reference to the deterministic mock [`GenesisConfig`].
#[inline]
pub fn embedded_genesis() -> &'static GenesisConfig {
    &EMBEDDED_GENESIS
}
