//! Deterministic mock genesis configuration and test key fixtures.
//!
//! 1:1 port of Go `chain/genesis/mock/embedded_genesis.go`.
//!
//! Provides `EMBEDDED_GENESIS` on `ChainIdentifier = 100` with three registered pillars,
//! pre-fused plasma for eight pillar keys plus the spork key and five users, ZNN/QSR token
//! definitions mirroring Alphanet, one legacy swap entry, and funded balances for `PILLAR1..=PILLAR8`,
//! `SPORK`, and `USER1..=USER5` (`USER6..=USER10` hold no genesis balance).

use std::collections::BTreeMap;
use std::sync::LazyLock;

use base64::Engine as _;
use num_bigint::BigInt;
use zenon_abi::abi::GoString;
use zenon_abi::constants::PILLAR_STAKE_AMOUNT;
use zenon_abi::definition::{DelegationInfo, LegacyPillarEntry, LEGACY_PILLAR_TYPE};
use zenon_common::types::{
    Hash, ZenonTokenStandard, PILLAR_CONTRACT, PLASMA_CONTRACT, QSR_TOKEN_STANDARD, STAKE_CONTRACT,
    ZNN_TOKEN_STANDARD,
};
use zenon_wallet::{derive_with_index, KeyPair};

use crate::config::{
    GenesisBlockConfig, GenesisBlocksConfig, GenesisConfig, GenesisFusionInfo, GenesisPillarInfo,
    GenesisSwapAssets, GenesisTokenInfo, PillarContractConfig, PlasmaContractConfig,
    SwapContractConfig, TokenContractConfig,
};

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
    hex::decode(stripped).expect("valid fixed hex constant")
}

fn must_derive(index: u32, seed_hex: &str) -> KeyPair {
    derive_with_index(index, &must_decode_hex(seed_hex)).expect("fixed test derivation succeeds")
}

/// First secp256k1 private key for swap/legacy-pillar tests (`Secp1PrvKey`).
pub static SECP1_PRV_KEY: LazyLock<Vec<u8>> = LazyLock::new(|| {
    must_decode_hex("0x7e412f0a36c21518519013a0f9b498f6bbd36b4c9861573e0662680d06cd2a40")
});

/// Base64-encoded uncompressed secp256k1 public key matching `SECP1_PRV_KEY` (`Secp1PubKeyB64`).
pub static SECP1_PUB_KEY_B64: LazyLock<String> = LazyLock::new(|| {
    let raw = must_decode_hex("0x047306c325fa7216723bee068c0f2ba1438217c22a0736df41434ac32ba38c04f55c8e3ef9be61377f191016df05ab0fcca8a0b9b505371101c460c59aeede6ab6");
    base64::engine::general_purpose::STANDARD.encode(raw)
});

/// Second secp256k1 private key for swap/legacy-pillar tests (`Secp2PrvKey`).
pub static SECP2_PRV_KEY: LazyLock<Vec<u8>> = LazyLock::new(|| {
    must_decode_hex("0xd7ef0ace1c32429605291c09fe4fb3c3dc7dde472e203b29c0911e199713c66e")
});

/// Base64-encoded uncompressed secp256k1 public key matching `SECP2_PRV_KEY` (`Secp2PubKeyB64`).
pub static SECP2_PUB_KEY_B64: LazyLock<String> = LazyLock::new(|| {
    let raw = must_decode_hex("0x047e21bcfbb9bba1da40e373922d8a14c19d11bd3b58eb0c2700f29655e389e70c9291e32d929b54ae6efc04ad3e3a82c1ebd8222ccc0e29ea1c4c3fb97f80f4fe");
    base64::engine::general_purpose::STANDARD.encode(raw)
});

const SPORK_SEED_HEX: &str = "0x01234567890123456789012345678900";
const PILLAR_SEED_HEX: &str = "0x01234567890123456789012345678901";
const USER_SEED_HEX: &str = "0x01234567890123456789012345678902";

pub static SPORK: LazyLock<KeyPair> = LazyLock::new(|| must_derive(1, SPORK_SEED_HEX));

pub static PILLAR1: LazyLock<KeyPair> = LazyLock::new(|| must_derive(1, PILLAR_SEED_HEX));
pub static PILLAR2: LazyLock<KeyPair> = LazyLock::new(|| must_derive(2, PILLAR_SEED_HEX));
pub static PILLAR3: LazyLock<KeyPair> = LazyLock::new(|| must_derive(3, PILLAR_SEED_HEX));
pub static PILLAR4: LazyLock<KeyPair> = LazyLock::new(|| must_derive(4, PILLAR_SEED_HEX));
pub static PILLAR5: LazyLock<KeyPair> = LazyLock::new(|| must_derive(5, PILLAR_SEED_HEX));
pub static PILLAR6: LazyLock<KeyPair> = LazyLock::new(|| must_derive(6, PILLAR_SEED_HEX));
pub static PILLAR7: LazyLock<KeyPair> = LazyLock::new(|| must_derive(7, PILLAR_SEED_HEX));
pub static PILLAR8: LazyLock<KeyPair> = LazyLock::new(|| must_derive(8, PILLAR_SEED_HEX));

pub static USER1: LazyLock<KeyPair> = LazyLock::new(|| must_derive(1, USER_SEED_HEX));
pub static USER2: LazyLock<KeyPair> = LazyLock::new(|| must_derive(2, USER_SEED_HEX));
pub static USER3: LazyLock<KeyPair> = LazyLock::new(|| must_derive(3, USER_SEED_HEX));
pub static USER4: LazyLock<KeyPair> = LazyLock::new(|| must_derive(4, USER_SEED_HEX));
pub static USER5: LazyLock<KeyPair> = LazyLock::new(|| must_derive(5, USER_SEED_HEX));
pub static USER6: LazyLock<KeyPair> = LazyLock::new(|| must_derive(6, USER_SEED_HEX));
pub static USER7: LazyLock<KeyPair> = LazyLock::new(|| must_derive(7, USER_SEED_HEX));
pub static USER8: LazyLock<KeyPair> = LazyLock::new(|| must_derive(8, USER_SEED_HEX));
pub static USER9: LazyLock<KeyPair> = LazyLock::new(|| must_derive(9, USER_SEED_HEX));
pub static USER10: LazyLock<KeyPair> = LazyLock::new(|| must_derive(10, USER_SEED_HEX));

/// All eight pillar key pairs in order (`PillarKeys`).
pub static PILLAR_KEYS: LazyLock<Vec<KeyPair>> = LazyLock::new(|| {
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
pub static ALL_KEY_PAIRS: LazyLock<Vec<KeyPair>> = LazyLock::new(|| {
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
) -> BTreeMap<ZenonTokenStandard, Option<BigInt>> {
    entries
        .iter()
        .map(|&(zts, amt)| (zts, Some(BigInt::from(amt))))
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
                amount: Some(PILLAR_STAKE_AMOUNT.clone()),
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
                amount: Some(PILLAR_STAKE_AMOUNT.clone()),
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
                amount: Some(PILLAR_STAKE_AMOUNT.clone()),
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
                total_supply: Some(BigInt::from(19_500_000_000_000_i64)),
                max_supply: Some(BigInt::from(4_611_686_018_427_387_903_i64)),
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
                total_supply: Some(BigInt::from(180_550_000_000_000_i64)),
                max_supply: Some(BigInt::from(4_611_686_018_427_387_903_i64)),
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
                amount: Some(BigInt::from(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR1.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(BigInt::from(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR2.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(BigInt::from(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR3.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(BigInt::from(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR4.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(BigInt::from(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR5.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(BigInt::from(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR6.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(BigInt::from(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR7.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(BigInt::from(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: PILLAR8.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::ZERO,
                amount: Some(BigInt::from(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: SPORK.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER1.address,
                id: Hash::from_hex_panic(
                    "117613e734b6cb0fd7b7583f5b0e863a3f0c856cd32fa36f1b60b464d068c5a6",
                ),
                amount: Some(BigInt::from(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: USER1.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER2.address,
                id: Hash::from_hex_panic(
                    "3d3179e499f839b47c60216b57f79e41264d408e2f21aa6f5462f25d5e094924",
                ),
                amount: Some(BigInt::from(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: USER2.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER3.address,
                id: Hash::ZERO,
                amount: Some(BigInt::from(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: USER3.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER4.address,
                id: Hash::ZERO,
                amount: Some(BigInt::from(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: USER4.address,
            }),
            Some(GenesisFusionInfo {
                owner: USER5.address,
                id: Hash::ZERO,
                amount: Some(BigInt::from(10_000 * ZEXP)),
                expiration_height: 0,
                beneficiary: USER5.address,
            }),
        ],
    }),
    swap_config: Some(SwapContractConfig {
        entries: vec![Some(GenesisSwapAssets {
            key_id_hash: Hash::from_hex_panic(SECP1_KEY_ID_HEX),
            znn: Some(BigInt::from(15_000 * ZEXP)),
            qsr: Some(BigInt::from(150_000 * ZEXP)),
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
