//! Unit tests ported 1:1 from Go `chain/genesis/{config,embedded_genesis,check_genesis}_test.go`
//! and `chain/genesis/mock/embedded_genesis_test.go`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use zenon_abi::abi::GoString;
use zenon_abi::constants::{COST_PER_FUSION_UNIT, FUSE_MIN_AMOUNT, PILLAR_STAKE_AMOUNT};
use zenon_abi::definition::{LegacyPillarEntry, PlasmaVariables, LEGACY_PILLAR_TYPE};
use zenon_common::encoding::base64::decode_base64;
use zenon_common::math::{WireInt, U256, U512};
use zenon_common::types::{
    Address, Hash, PILLAR_CONTRACT, PLASMA_CONTRACT, QSR_TOKEN_STANDARD, STAKE_CONTRACT,
    ZNN_TOKEN_STANDARD,
};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> std::io::Result<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("zenon-genesis-unit-{}-{id}", std::process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn u512_to_wire(u: U512) -> WireInt {
    let mut buf = [0u8; 64];
    u.to_be_bytes_into(&mut buf);
    WireInt::from_be_unsigned(&buf)
}

fn wire_p256() -> WireInt {
    let mut be = [0u8; 33];
    be[0] = 1;
    WireInt::from_be_unsigned(&be)
}

fn wire_add_u64(val: &WireInt, rhs: u64) -> WireInt {
    let mag = match val {
        WireInt::Inline { neg, mag } => {
            assert!(!*neg, "wire_add_u64 expects non-negative input");
            mag.widen::<8>()
        }
        WireInt::Oversized { neg, mag_be } => {
            assert!(!*neg, "wire_add_u64 expects non-negative input");
            U512::from_be_slice(mag_be).unwrap()
        }
    };
    let sum = mag.checked_add(U512::from_u64(rhs)).unwrap();
    u512_to_wire(sum)
}

use crate::check::{
    check_fields_exist, check_genesis, check_genesis_check_sum, check_pillar_balance,
    check_plasma_info, check_swap_account, check_token_total_supply,
};
use crate::config::{
    make_embedded_genesis_config, read_genesis_config_from_file, GenesisBlockConfig,
    GenesisBlocksConfig, GenesisConfig, GenesisFusionInfo, GenesisPillarInfo, GenesisSwapAssets,
    GenesisTokenInfo, PillarContractConfig, PlasmaContractConfig, SporkConfig, SwapContractConfig,
    TokenContractConfig,
};
use crate::embedded_genesis::{embedded_genesis, EMBEDDED_GENESIS_JSON};
use crate::errors::{GenesisError, GenesisErrorKind};
use crate::genesis::new_genesis;
use crate::mock;

// ============================================================================
// config_test.go
// ============================================================================

const EMPTY_GENESIS_JSON_STR: &str = r#"
{
	"ChainIdentifier": 100,
	"ExtraData": "",
	"GenesisTimestampSec": 1000000000,
	"SporkAddress": "z1qqv2fnc3avjg39dcste4c5lag7l42xyykjf49w",
	"PillarConfig": {
		"Pillars": [],
		"Delegations": [],
		"LegacyEntries": []
	},
	"TokenConfig": {
		"Tokens": []
	},
	"PlasmaConfig": {
		"Fusions": []
	},
	"SwapConfig": {
		"Entries": []
	},
	"SporkConfig": {
		"Sporks": []
	},
	"GenesisBlocks": {
		"Blocks": []
	}
}"#;

const EMPTY_HASH_HEX: &str = "30a9c36aa27d0b441eff8328a277e417ae0f1661f298f6376858f6819492811a";

#[test]
fn test_genesis_to_from_json() {
    let dir = TestDir::new().unwrap();
    let genesis_file = dir.path().join("genesis.json");
    fs::write(&genesis_file, EMPTY_GENESIS_JSON_STR).unwrap();

    let config = read_genesis_config_from_file(&genesis_file)
        .unwrap()
        .expect("expected genesis store");
    assert_eq!(
        config.get_genesis_momentum().hash.to_string(),
        EMPTY_HASH_HEX
    );
}

#[test]
fn test_partially_written_file() {
    let bytes = EMPTY_GENESIS_JSON_STR.as_bytes();
    let dir = TestDir::new().unwrap();
    let genesis_file = dir.path().join("genesis.json");
    for i in 0..(bytes.len() - 5) {
        fs::write(&genesis_file, &bytes[..i]).unwrap();
        let err = match read_genesis_config_from_file(&genesis_file) {
            Ok(_) => panic!("expected IncompleteGenesisJson at prefix len {i}"),
            Err(e) => e,
        };
        assert_eq!(
            err,
            GenesisError::IncompleteGenesisJson,
            "unexpected error {err:?} for prefix `{}`",
            String::from_utf8_lossy(&bytes[..i])
        );
    }
}

#[test]
fn test_malformed_genesis() {
    let dir = TestDir::new().unwrap();
    let genesis_file = dir.path().join("genesis.json");
    fs::write(&genesis_file, br#"{"a":"aaaa"]}"#).unwrap();
    let err = read_genesis_config_from_file(&genesis_file).err().unwrap();
    assert_eq!(err, GenesisError::InvalidGenesisJson);
}

#[test]
fn test_empty_genesis() {
    let dir = TestDir::new().unwrap();
    let genesis_file = dir.path().join("genesis.json");
    fs::write(&genesis_file, b"{}").unwrap();
    let err = read_genesis_config_from_file(&genesis_file).err().unwrap();
    assert_eq!(err, GenesisError::InvalidGenesisConfig);
}

#[test]
fn test_empty_path_and_missing_path_and_null_json() {
    assert!(read_genesis_config_from_file("").unwrap().is_none());

    let dir = TestDir::new().unwrap();
    let missing = dir.path().join("does-not-exist.json");
    assert_eq!(
        read_genesis_config_from_file(&missing).err().unwrap(),
        GenesisError::InvalidGenesisPath
    );

    let null_file = dir.path().join("null.json");
    fs::write(&null_file, b"null").unwrap();
    assert_eq!(
        read_genesis_config_from_file(&null_file).err().unwrap(),
        GenesisError::InvalidGenesisConfig
    );

    // Passing an existing directory succeeds `File::open` and fails `read_to_end` with EISDIR,
    // mapping to `InvalidGenesisJson` (matching Go `os.Open` + `json.NewDecoder(file).Decode`).
    #[cfg(unix)]
    assert_eq!(
        read_genesis_config_from_file(dir.path()).err().unwrap(),
        GenesisError::InvalidGenesisJson
    );
}

#[test]
fn test_panic_during_validation_returns_error() {
    let bad = EMPTY_GENESIS_JSON_STR.replacen(
        r#""Fusions": []"#,
        r#""Fusions": [{"owner": "z1qqv2fnc3avjg39dcste4c5lag7l42xyykjf49w", "id": "30a9c36aa27d0b441eff8328a277e417ae0f1661f298f6376858f6819492811a", "amount": null, "withdrawHeight": 0, "beneficiaryAddress": "z1qqv2fnc3avjg39dcste4c5lag7l42xyykjf49w"}]"#,
        1,
    );
    let dir = TestDir::new().unwrap();
    let genesis_file = dir.path().join("genesis.json");
    fs::write(&genesis_file, bad).unwrap();

    let res = read_genesis_config_from_file(&genesis_file);
    assert_eq!(res.err(), Some(GenesisError::InvalidGenesisConfig));
}

#[test]
fn test_balance_check_fails_without_genesis_block() {
    let bad = EMPTY_GENESIS_JSON_STR.replacen(
        r#""Fusions": []"#,
        r#""Fusions": [{"owner": "z1qqv2fnc3avjg39dcste4c5lag7l42xyykjf49w", "id": "30a9c36aa27d0b441eff8328a277e417ae0f1661f298f6376858f6819492811a", "amount": 5000000000, "withdrawHeight": 0, "beneficiaryAddress": "z1qqv2fnc3avjg39dcste4c5lag7l42xyykjf49w"}]"#,
        1,
    );
    let dir = TestDir::new().unwrap();
    let genesis_file = dir.path().join("genesis.json");
    fs::write(&genesis_file, bad).unwrap();

    let res = read_genesis_config_from_file(&genesis_file);
    assert_eq!(res.err(), Some(GenesisError::InvalidGenesisConfig));
}

// ============================================================================
// check_genesis_test.go
// ============================================================================

fn check_user_a() -> Address {
    Address::parse_panic("z1qq6eg8n43g032hanpsfp02qcdmv7zfj3y2lt5d")
}

fn check_user_b() -> Address {
    Address::parse_panic("z1qqleq9qc2u3039fly4ld5qgngdeapa3yks0e3l")
}

fn check_spork() -> Address {
    Address::parse_panic("z1qq9n7fpaqd8lpcljandzmx4xtku9w4ftwyg0mq")
}

fn valid_check_config() -> GenesisConfig {
    let stake = PILLAR_STAKE_AMOUNT;
    let fused = FUSE_MIN_AMOUNT;
    let user_a = check_user_a();
    let spork = check_spork();

    let mut pillar_bal = BTreeMap::new();
    pillar_bal.insert(ZNN_TOKEN_STANDARD, Some(WireInt::from_u256(stake)));

    let mut plasma_bal = BTreeMap::new();
    plasma_bal.insert(QSR_TOKEN_STANDARD, Some(WireInt::from_u256(fused)));

    let mut user_a_bal = BTreeMap::new();
    user_a_bal.insert(ZNN_TOKEN_STANDARD, Some(WireInt::from_u64(100)));
    user_a_bal.insert(QSR_TOKEN_STANDARD, Some(WireInt::from_u64(50)));

    GenesisConfig {
        chain_identifier: 100,
        extra_data: String::new(),
        genesis_timestamp_sec: 1_000_000_000,
        spork_address: Some(spork),
        pillar_config: Some(PillarContractConfig {
            pillars: vec![Some(GenesisPillarInfo {
                name: GoString::from("pillar"),
                block_producing_address: user_a,
                reward_withdraw_address: user_a,
                stake_address: user_a,
                amount: Some(WireInt::from_u256(stake)),
                registration_time: 0,
                revoke_time: 0,
                give_block_reward_percentage: 0,
                give_delegate_reward_percentage: 100,
                pillar_type: LEGACY_PILLAR_TYPE,
            })],
            delegations: vec![],
            legacy_entries: vec![Some(LegacyPillarEntry {
                key_id_hash: Hash::from_hex_panic(
                    "01e209fc055989dbcc2b31f28aac892a0d1f4dd3f6dfb5921835537d0e11fbb1",
                ),
                pillar_count: 1,
            })],
        }),
        token_config: Some(TokenContractConfig {
            tokens: vec![
                Some(GenesisTokenInfo {
                    owner: PILLAR_CONTRACT,
                    token_name: GoString::from("ZNN"),
                    token_symbol: GoString::from("ZNN"),
                    token_domain: GoString::new(),
                    total_supply: Some(WireInt::from_u256(
                        stake.checked_add(U256::from_u64(100)).unwrap(),
                    )),
                    max_supply: Some(WireInt::from_i64(4_611_686_018_427_387_903_i64)),
                    decimals: 8,
                    is_mintable: false,
                    is_burnable: false,
                    is_utility: false,
                    token_standard: ZNN_TOKEN_STANDARD,
                }),
                Some(GenesisTokenInfo {
                    owner: STAKE_CONTRACT,
                    token_name: GoString::from("QSR"),
                    token_symbol: GoString::from("QSR"),
                    token_domain: GoString::new(),
                    total_supply: Some(WireInt::from_u256(
                        fused.checked_add(U256::from_u64(50)).unwrap(),
                    )),
                    max_supply: Some(WireInt::from_i64(4_611_686_018_427_387_903_i64)),
                    decimals: 8,
                    is_mintable: false,
                    is_burnable: false,
                    is_utility: false,
                    token_standard: QSR_TOKEN_STANDARD,
                }),
            ],
        }),
        plasma_config: Some(PlasmaContractConfig {
            fusions: vec![Some(GenesisFusionInfo {
                owner: user_a,
                id: Hash::from_hex_panic(
                    "85b559d52ef7e23b358cbceb12aeadcf5397bad860d8d50c4cd348246379e913",
                ),
                amount: Some(WireInt::from_u256(fused)),
                expiration_height: 0,
                beneficiary: user_a,
            })],
            variables: None,
        }),
        swap_config: Some(SwapContractConfig {
            entries: vec![Some(GenesisSwapAssets {
                key_id_hash: Hash::from_hex_panic(
                    "04ceaccbda764cbcdb57ec9d5bdbb4af062582691ef16f1ce1aaf4bc912303ce",
                ),
                znn: Some(WireInt::from_u64(5)),
                qsr: Some(WireInt::from_u64(5)),
            })],
        }),
        spork_config: None,
        genesis_blocks: Some(GenesisBlocksConfig {
            blocks: vec![
                Some(GenesisBlockConfig {
                    address: PILLAR_CONTRACT,
                    balance_list: pillar_bal,
                }),
                Some(GenesisBlockConfig {
                    address: PLASMA_CONTRACT,
                    balance_list: plasma_bal,
                }),
                Some(GenesisBlockConfig {
                    address: user_a,
                    balance_list: user_a_bal,
                }),
            ],
        }),
    }
}

fn set_fusion(g: &mut GenesisConfig, amount: WireInt) {
    let total = wire_add_u64(&amount, 50);
    g.plasma_config.as_mut().unwrap().fusions[0]
        .as_mut()
        .unwrap()
        .amount = Some(amount.clone());
    g.genesis_blocks.as_mut().unwrap().blocks[1]
        .as_mut()
        .unwrap()
        .balance_list
        .insert(QSR_TOKEN_STANDARD, Some(amount));
    g.token_config.as_mut().unwrap().tokens[1]
        .as_mut()
        .unwrap()
        .total_supply = Some(total);
}

fn aggregate_checks(g: &GenesisConfig) -> Result<(), GenesisError> {
    check_fields_exist(Some(g))?;
    check_plasma_info(g)?;
    check_swap_account(g)?;
    check_pillar_balance(g)?;
    check_token_total_supply(g)?;
    Ok(())
}

fn write_config(dir: &TestDir, g: &GenesisConfig) -> PathBuf {
    let data = serde_json::to_vec(g).unwrap();
    let file = dir.path().join("genesis.json");
    fs::write(&file, data).unwrap();
    file
}

#[test]
fn test_check_genesis_accepts_valid_config() {
    let g = valid_check_config();
    check_genesis(Some(&g)).unwrap();
    let dir = TestDir::new().unwrap();
    let store = read_genesis_config_from_file(write_config(&dir, &g))
        .unwrap()
        .expect("expected a genesis store");
    assert_eq!(store.chain_identifier(), 100);
}

/// Port of go-zenon-v1 `TestGenesisPlasmaConfigVariablesRoundTripAndValidation`.
#[test]
fn test_genesis_plasma_config_variables_round_trip_and_validation() {
    let flat = PlasmaVariables {
        max_base_plasma_in_momentum: 25_200_000,
        fused_plasma_target: 21_000_000,
        pow_plasma_target: 1_050_000,
        max_price_change_percent: 10,
        price_change_denominator: 20,
    };
    let with_variables = |chain_identifier, variables| {
        let mut g = valid_check_config();
        g.chain_identifier = chain_identifier;
        g.plasma_config.as_mut().unwrap().variables = variables;
        g
    };
    let hash = |g: &GenesisConfig| crate::new_genesis_concrete(g).momentum().hash;

    let base = with_variables(73404, None);
    check_genesis(Some(&base)).unwrap();
    assert!(!serde_json::to_string(&base)
        .unwrap()
        .contains("\"Variables\""));

    let high = with_variables(73404, Some(flat));
    check_genesis(Some(&high)).unwrap();
    assert_ne!(hash(&high), hash(&base));

    let parsed = crate::decode_genesis_config_json(&serde_json::to_vec(&high).unwrap()).unwrap();
    assert_eq!(parsed, high);
    assert_eq!(hash(&parsed), hash(&high));

    let too_small = PlasmaVariables {
        max_base_plasma_in_momentum: 100,
        fused_plasma_target: 50,
        pow_plasma_target: 50,
        ..flat
    };
    for bad in [
        with_variables(1, Some(flat)),
        with_variables(100, Some(too_small)),
    ] {
        let err = check_genesis(Some(&bad)).unwrap_err();
        assert_eq!(err.kind(), GenesisErrorKind::InvalidPlasmaVariables);
        assert!(std::panic::catch_unwind(|| crate::new_genesis_concrete(&bad)).is_err());
    }
}

#[test]
fn test_check_genesis_rejects_invalid_entries() {
    type Mutator = fn(&mut GenesisConfig);

    let cases: &[(&str, Mutator, GenesisErrorKind)] = &[
        (
            "negative balance",
            |g| {
                g.genesis_blocks.as_mut().unwrap().blocks[2]
                    .as_mut()
                    .unwrap()
                    .balance_list
                    .insert(ZNN_TOKEN_STANDARD, Some(WireInt::from_i64(-1)));
                let mut bal = BTreeMap::new();
                bal.insert(ZNN_TOKEN_STANDARD, Some(WireInt::from_u64(101)));
                g.genesis_blocks
                    .as_mut()
                    .unwrap()
                    .blocks
                    .push(Some(GenesisBlockConfig {
                        address: check_user_b(),
                        balance_list: bal,
                    }));
            },
            GenesisErrorKind::NegativeBalance,
        ),
        (
            "negative fusion",
            |g| {
                let unit = U256::from_u64(COST_PER_FUSION_UNIT);
                g.plasma_config.as_mut().unwrap().fusions[0]
                    .as_mut()
                    .unwrap()
                    .amount = Some(WireInt::from_u256(
                    FUSE_MIN_AMOUNT.checked_add(unit).unwrap(),
                ));
                g.plasma_config
                    .as_mut()
                    .unwrap()
                    .fusions
                    .push(Some(GenesisFusionInfo {
                        owner: check_user_b(),
                        id: Hash::from_hex_panic(
                            "8d3a261582f0f7d01b0a7c6024da87e5637b5929cb71bc0f954cf14093e3059e",
                        ),
                        amount: Some(WireInt::from_i64(-(COST_PER_FUSION_UNIT as i64))),
                        expiration_height: 0,
                        beneficiary: check_user_b(),
                    }));
            },
            GenesisErrorKind::NegativeFusion,
        ),
        (
            "negative swap amount",
            |g| {
                g.swap_config.as_mut().unwrap().entries[0]
                    .as_mut()
                    .unwrap()
                    .qsr = Some(WireInt::from_i64(-1));
            },
            GenesisErrorKind::NegativeSwapAmount,
        ),
        (
            "duplicate address and token",
            |g| {
                let mut b1 = BTreeMap::new();
                b1.insert(ZNN_TOKEN_STANDARD, Some(WireInt::from_u64(50)));
                b1.insert(QSR_TOKEN_STANDARD, Some(WireInt::from_u64(50)));
                g.genesis_blocks.as_mut().unwrap().blocks[2]
                    .as_mut()
                    .unwrap()
                    .balance_list = b1;
                let mut b2 = BTreeMap::new();
                b2.insert(ZNN_TOKEN_STANDARD, Some(WireInt::from_u64(50)));
                g.genesis_blocks
                    .as_mut()
                    .unwrap()
                    .blocks
                    .push(Some(GenesisBlockConfig {
                        address: check_user_a(),
                        balance_list: b2,
                    }));
            },
            GenesisErrorKind::DuplicateAddress,
        ),
        (
            "zero legacy slots",
            |g| {
                g.pillar_config.as_mut().unwrap().legacy_entries[0]
                    .as_mut()
                    .unwrap()
                    .pillar_count = 0;
            },
            GenesisErrorKind::ZeroLegacySlots,
        ),
        (
            "non-standard pillar stake",
            |g| {
                g.pillar_config.as_mut().unwrap().pillars[0]
                    .as_mut()
                    .unwrap()
                    .amount = Some(WireInt::from_u64(1));
                g.genesis_blocks.as_mut().unwrap().blocks[0]
                    .as_mut()
                    .unwrap()
                    .balance_list
                    .insert(ZNN_TOKEN_STANDARD, Some(WireInt::from_u64(1)));
                g.token_config.as_mut().unwrap().tokens[0]
                    .as_mut()
                    .unwrap()
                    .total_supply = Some(WireInt::from_u64(101));
            },
            GenesisErrorKind::PillarStakeAmount,
        ),
        (
            "pillar stake above the standard amount",
            |g| {
                let more = PILLAR_STAKE_AMOUNT.checked_add(U256::ONE).unwrap();
                g.pillar_config.as_mut().unwrap().pillars[0]
                    .as_mut()
                    .unwrap()
                    .amount = Some(WireInt::from_u256(more));
                g.genesis_blocks.as_mut().unwrap().blocks[0]
                    .as_mut()
                    .unwrap()
                    .balance_list
                    .insert(ZNN_TOKEN_STANDARD, Some(WireInt::from_u256(more)));
                g.token_config.as_mut().unwrap().tokens[0]
                    .as_mut()
                    .unwrap()
                    .total_supply = Some(WireInt::from_u256(
                    more.checked_add(U256::from_u64(100)).unwrap(),
                ));
            },
            GenesisErrorKind::PillarStakeAmount,
        ),
        (
            "zero fusion",
            |g| set_fusion(g, WireInt::zero()),
            GenesisErrorKind::InvalidFusionAmount,
        ),
        (
            "fusion below the fuse minimum",
            |g| {
                set_fusion(
                    g,
                    WireInt::from_u256(
                        FUSE_MIN_AMOUNT
                            .checked_sub(U256::from_u64(COST_PER_FUSION_UNIT))
                            .unwrap(),
                    ),
                )
            },
            GenesisErrorKind::InvalidFusionAmount,
        ),
        (
            "fusion not a whole fusion unit",
            |g| {
                set_fusion(
                    g,
                    WireInt::from_u256(FUSE_MIN_AMOUNT.checked_add(U256::ONE).unwrap()),
                )
            },
            GenesisErrorKind::InvalidFusionAmount,
        ),
        (
            "fusion wider than uint256",
            |g| {
                let p256_u512 = U512::from_be_slice(&{
                    let mut be = [0u8; 33];
                    be[0] = 1;
                    be
                })
                .unwrap();
                let prod = p256_u512
                    .checked_mul(U512::from_u64(COST_PER_FUSION_UNIT))
                    .unwrap();
                set_fusion(g, u512_to_wire(prod));
            },
            GenesisErrorKind::AmountOverflow,
        ),
        (
            "balance wider than uint256",
            |g| {
                let huge = wire_p256();
                let total = PILLAR_STAKE_AMOUNT
                    .widen::<8>()
                    .checked_add(
                        U512::from_be_slice(&{
                            let mut be = [0u8; 33];
                            be[0] = 1;
                            be
                        })
                        .unwrap(),
                    )
                    .unwrap();
                g.genesis_blocks.as_mut().unwrap().blocks[2]
                    .as_mut()
                    .unwrap()
                    .balance_list
                    .insert(ZNN_TOKEN_STANDARD, Some(huge));
                g.token_config.as_mut().unwrap().tokens[0]
                    .as_mut()
                    .unwrap()
                    .total_supply = Some(u512_to_wire(total));
            },
            GenesisErrorKind::AmountOverflow,
        ),
        (
            "swap amount wider than uint256",
            |g| {
                g.swap_config.as_mut().unwrap().entries[0]
                    .as_mut()
                    .unwrap()
                    .znn = Some(wire_p256());
            },
            GenesisErrorKind::AmountOverflow,
        ),
        (
            "max supply wider than uint256",
            |g| {
                g.token_config.as_mut().unwrap().tokens[0]
                    .as_mut()
                    .unwrap()
                    .max_supply = Some(wire_p256());
            },
            GenesisErrorKind::AmountOverflow,
        ),
        (
            "negative max supply",
            |g| {
                g.token_config.as_mut().unwrap().tokens[0]
                    .as_mut()
                    .unwrap()
                    .max_supply = Some(WireInt::from_i64(-1));
            },
            GenesisErrorKind::NegativeSupply,
        ),
    ];

    for &(name, mutate, want) in cases {
        let mut g = valid_check_config();
        mutate(&mut g);
        aggregate_checks(&g)
            .unwrap_or_else(|e| panic!("case `{name}` should pass aggregate checks, got {e}"));
        let err =
            check_genesis(Some(&g)).expect_err(&format!("case `{name}`: expected error {want:?}"));
        assert!(
            err.is(want),
            "case `{name}`: CheckGenesis expected {want:?}, got {err:?}"
        );
        let dir = TestDir::new().unwrap();
        let file_err = read_genesis_config_from_file(write_config(&dir, &g))
            .err()
            .unwrap_or_else(|| panic!("case `{name}`: expected ErrInvalidGenesisConfig"));
        assert_eq!(
            file_err,
            GenesisError::InvalidGenesisConfig,
            "case `{name}`: ReadGenesisConfigFromFile expected InvalidGenesisConfig, got {file_err:?}"
        );
    }
}

#[test]
fn test_check_genesis_rejects_nil_entries() {
    type Mutator = fn(&mut GenesisConfig);

    let err = check_genesis(None).unwrap_err();
    assert!(err.is(GenesisErrorKind::NilEntry), "got {err:?}");

    let cases: &[(&str, Mutator, GenesisErrorKind)] = &[
        (
            "nil genesis block",
            |g| g.genesis_blocks.as_mut().unwrap().blocks[1] = None,
            GenesisErrorKind::NilEntry,
        ),
        (
            "nil balance",
            |g| {
                g.genesis_blocks.as_mut().unwrap().blocks[2]
                    .as_mut()
                    .unwrap()
                    .balance_list
                    .insert(ZNN_TOKEN_STANDARD, None);
            },
            GenesisErrorKind::NilAmount,
        ),
        (
            "nil fusion",
            |g| g.plasma_config.as_mut().unwrap().fusions[0] = None,
            GenesisErrorKind::NilEntry,
        ),
        (
            "nil fusion amount",
            |g| {
                g.plasma_config.as_mut().unwrap().fusions[0]
                    .as_mut()
                    .unwrap()
                    .amount = None;
            },
            GenesisErrorKind::NilAmount,
        ),
        (
            "nil swap entry",
            |g| g.swap_config.as_mut().unwrap().entries[0] = None,
            GenesisErrorKind::NilEntry,
        ),
        (
            "nil swap amount",
            |g| {
                g.swap_config.as_mut().unwrap().entries[0]
                    .as_mut()
                    .unwrap()
                    .znn = None;
            },
            GenesisErrorKind::NilAmount,
        ),
        (
            "nil token",
            |g| g.token_config.as_mut().unwrap().tokens[1] = None,
            GenesisErrorKind::NilEntry,
        ),
        (
            "nil token supply",
            |g| {
                g.token_config.as_mut().unwrap().tokens[1]
                    .as_mut()
                    .unwrap()
                    .total_supply = None;
            },
            GenesisErrorKind::NilAmount,
        ),
        (
            "nil legacy entry",
            |g| g.pillar_config.as_mut().unwrap().legacy_entries[0] = None,
            GenesisErrorKind::NilEntry,
        ),
        (
            "nil pillar",
            |g| g.pillar_config.as_mut().unwrap().pillars[0] = None,
            GenesisErrorKind::NilEntry,
        ),
        (
            "nil pillar amount",
            |g| {
                g.pillar_config.as_mut().unwrap().pillars[0]
                    .as_mut()
                    .unwrap()
                    .amount = None;
            },
            GenesisErrorKind::PillarStakeAmount,
        ),
        (
            "nil max supply",
            |g| {
                g.token_config.as_mut().unwrap().tokens[0]
                    .as_mut()
                    .unwrap()
                    .max_supply = None;
            },
            GenesisErrorKind::NilAmount,
        ),
        (
            "nil delegation",
            |g| g.pillar_config.as_mut().unwrap().delegations = vec![None],
            GenesisErrorKind::NilEntry,
        ),
        (
            "nil spork",
            |g| {
                g.spork_config = Some(SporkConfig { sporks: vec![None] });
            },
            GenesisErrorKind::NilEntry,
        ),
    ];

    for &(name, mutate, want) in cases {
        let mut g = valid_check_config();
        mutate(&mut g);
        let err =
            check_genesis(Some(&g)).expect_err(&format!("case `{name}`: expected error {want:?}"));
        assert!(
            err.is(want),
            "case `{name}`: CheckGenesis expected {want:?}, got {err:?}"
        );
    }
}

#[test]
fn test_check_genesis_allows_split_token_entries() {
    let merged = valid_check_config();
    let mut split = valid_check_config();

    let mut b1 = BTreeMap::new();
    b1.insert(ZNN_TOKEN_STANDARD, Some(WireInt::from_u64(100)));
    split.genesis_blocks.as_mut().unwrap().blocks[2]
        .as_mut()
        .unwrap()
        .balance_list = b1;

    let mut b2 = BTreeMap::new();
    b2.insert(QSR_TOKEN_STANDARD, Some(WireInt::from_u64(50)));
    split
        .genesis_blocks
        .as_mut()
        .unwrap()
        .blocks
        .push(Some(GenesisBlockConfig {
            address: check_user_a(),
            balance_list: b2,
        }));

    check_genesis(Some(&split)).unwrap();
    assert_eq!(
        new_genesis(&split).get_genesis_momentum().hash,
        new_genesis(&merged).get_genesis_momentum().hash
    );
}

#[test]
fn test_devnet_genesis_fixture_passes() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("devnet_genesis.json");
    let store = read_genesis_config_from_file(&fixture)
        .unwrap()
        .expect("expected a genesis store");
    assert_eq!(store.chain_identifier(), 69);
    assert_eq!(store.get_genesis_momentum().height, 1);
}

// ============================================================================
// embedded_genesis_test.go
// ============================================================================

const EMBEDDED_GENESIS_HASH_HEX: &str =
    "9e204601d1b7b1427fe12bc82622e610d8a6ad43c40abf020eb66e538bb8eeb0";

#[test]
fn test_embedded_genesis_fields_exist() {
    check_fields_exist(Some(embedded_genesis())).unwrap();
}

#[test]
fn test_embedded_genesis_plasma_info() {
    check_plasma_info(embedded_genesis()).unwrap();
}

#[test]
fn test_embedded_genesis_swap_account() {
    check_swap_account(embedded_genesis()).unwrap();
}

#[test]
fn test_embedded_genesis_pillar_balance() {
    check_pillar_balance(embedded_genesis()).unwrap();
}

#[test]
fn test_embedded_genesis_token_total_supply() {
    check_token_total_supply(embedded_genesis()).unwrap();
}

#[test]
fn test_embedded_genesis_checksum() {
    let expected = Hash::from_hex_panic(EMBEDDED_GENESIS_HASH_HEX);
    check_genesis_check_sum(embedded_genesis(), expected).unwrap();

    let gen = make_embedded_genesis_config().unwrap();
    assert_eq!(gen.get_genesis_momentum().hash, expected);
    assert!(gen.is_genesis_momentum(expected));
    assert!(!EMBEDDED_GENESIS_JSON.is_empty());
}

#[test]
fn test_embedded_genesis_passes_check_genesis() {
    check_genesis(Some(embedded_genesis())).unwrap();
}

// ============================================================================
// mock/embedded_genesis_test.go
// ============================================================================

const MOCK_GENESIS_HASH_HEX: &str =
    "0385d849ee33b94c8783288c148e3ae741c2ecec98b08b3f59d6bcc219168fe5";

#[test]
fn test_mock_genesis_fields_exist() {
    check_fields_exist(Some(mock::embedded_genesis())).unwrap();
}

#[test]
fn test_mock_genesis_plasma_info() {
    check_plasma_info(mock::embedded_genesis()).unwrap();
}

#[test]
fn test_mock_genesis_swap_account() {
    check_swap_account(mock::embedded_genesis()).unwrap();
}

#[test]
fn test_mock_genesis_pillar_balance() {
    check_pillar_balance(mock::embedded_genesis()).unwrap();
}

#[test]
fn test_mock_genesis_token_total_supply() {
    check_token_total_supply(mock::embedded_genesis()).unwrap();
}

#[test]
fn test_mock_genesis_checksum() {
    let expected = Hash::from_hex_panic(MOCK_GENESIS_HASH_HEX);
    check_genesis_check_sum(mock::embedded_genesis(), expected).unwrap();
}

#[test]
fn test_mock_genesis_passes_check_genesis() {
    check_genesis(Some(mock::embedded_genesis())).unwrap();
}

// ============================================================================
// Additional Go parity & edge-case tests
// ============================================================================

#[test]
fn test_go_json_omitted_and_null_fields() {
    use crate::config::decode_genesis_config_json;

    // Omitted `pillarCount` defaults to 0 (matching Go encoding/json) and is rejected by
    // `CheckLegacyEntries` with `ZeroLegacySlots` (not as malformed JSON).
    let raw = EMPTY_GENESIS_JSON_STR.replacen(
        r#""LegacyEntries": []"#,
        r#""LegacyEntries": [{"keyIdHash": "01e209fc055989dbcc2b31f28aac892a0d1f4dd3f6dfb5921835537d0e11fbb1"}]"#,
        1,
    );
    let cfg = decode_genesis_config_json(raw.as_bytes()).unwrap();
    let err = check_genesis(Some(&cfg)).unwrap_err();
    assert!(err.is(GenesisErrorKind::ZeroLegacySlots), "got {err:?}");

    // `null` slices and maps decode as empty (matching Go encoding/json).
    let with_nulls = r#"{
        "ChainIdentifier": 100,
        "ExtraData": null,
        "GenesisTimestampSec": 1000000000,
        "SporkAddress": "z1qqv2fnc3avjg39dcste4c5lag7l42xyykjf49w",
        "PillarConfig": {"Pillars": null, "Delegations": null, "LegacyEntries": null},
        "TokenConfig": {"Tokens": null},
        "PlasmaConfig": {"Fusions": null},
        "SwapConfig": {"Entries": null},
        "SporkConfig": null,
        "GenesisBlocks": {"Blocks": null}
    }"#;
    let cfg = decode_genesis_config_json(with_nulls.as_bytes()).unwrap();
    check_genesis(Some(&cfg)).unwrap();

    // Truncated JSON keyword mid-document yields `IncompleteGenesisJson`.
    let truncated_kw = r#"{"ChainIdentifier": 1, "TokenConfig": {"Tokens": [{"isMintable": tru"#;
    assert_eq!(
        decode_genesis_config_json(truncated_kw.as_bytes()).unwrap_err(),
        GenesisError::IncompleteGenesisJson
    );

    // Truncated JSON numbers at EOF yield `IncompleteGenesisJson` (matching Go `unexpected EOF`),
    // while malformed numbers still yield `InvalidGenesisJson`.
    for truncated in [
        "-",
        r#"{"GenesisTimestampSec": -"#,
        r#"{"GenesisTimestampSec": 0."#,
        r#"{"GenesisTimestampSec": 12."#,
        r#"{"GenesisTimestampSec": 1e"#,
        r#"{"GenesisTimestampSec": 1e+"#,
        r#"{"GenesisTimestampSec": 1e-"#,
        r#"{"GenesisTimestampSec": -1.5E+"#,
        r#"{"GenesisTimestampSec": -0.25E-"#,
    ] {
        assert_eq!(
            decode_genesis_config_json(truncated.as_bytes()).unwrap_err(),
            GenesisError::IncompleteGenesisJson,
            "expected IncompleteGenesisJson for `{truncated}`"
        );
    }

    for malformed in [
        r#"{"GenesisTimestampSec": --"#,
        r#"{"GenesisTimestampSec": 01."#,
        r#"{"GenesisTimestampSec": 1.."#,
        r#"{"GenesisTimestampSec": 1e++"#,
        r#"{"GenesisTimestampSec": -}"#,
        r#"{"GenesisTimestampSec": 1.}"#,
        r#"{"GenesisTimestampSec": 1e}"#,
        r#"{"a": ] -"#,
        r#"{"a": "x" -"#,
    ] {
        assert_eq!(
            decode_genesis_config_json(malformed.as_bytes()).unwrap_err(),
            GenesisError::InvalidGenesisJson,
            "expected InvalidGenesisJson for `{malformed}`"
        );
    }
}

#[test]
fn test_repeated_empty_balance_address_builds_linearly() {
    let base = valid_check_config();
    let expected_hash = new_genesis(&base).get_genesis_momentum().hash;

    let mut repeated = valid_check_config();
    for _ in 0..500 {
        repeated
            .genesis_blocks
            .as_mut()
            .unwrap()
            .blocks
            .push(Some(GenesisBlockConfig {
                address: check_user_a(),
                balance_list: BTreeMap::new(),
            }));
    }
    check_genesis(Some(&repeated)).unwrap();
    assert_eq!(
        new_genesis(&repeated).get_genesis_momentum().hash,
        expected_hash
    );
}

#[test]
fn test_mock_key_fixtures() {
    assert_eq!(mock::SECP1_PRV_KEY.len(), 32);
    assert_eq!(mock::SECP2_PRV_KEY.len(), 32);
    assert_eq!(decode_base64(&mock::SECP1_PUB_KEY_B64).unwrap().len(), 65);
    assert_eq!(decode_base64(&mock::SECP2_PUB_KEY_B64).unwrap().len(), 65);
    assert_eq!(mock::PILLAR_KEYS.len(), 8);
    assert_eq!(mock::ALL_KEY_PAIRS.len(), 19);
    assert_eq!(
        mock::embedded_genesis().spork_address,
        Some(mock::SPORK.address)
    );
}

#[test]
fn test_check_genesis_checksum_mismatch() {
    let err = check_genesis_check_sum(mock::embedded_genesis(), Hash::ZERO).unwrap_err();
    assert!(err.is(GenesisErrorKind::CheckFailed));
    assert!(err.to_string().contains("invalid genesis-momentum hash"));
}

#[test]
fn test_definition_conversions_roundtrip() {
    let cfg = valid_check_config();

    let p = cfg.pillar_config.as_ref().unwrap().pillars[0]
        .as_ref()
        .unwrap();
    let p_def = p.try_to_definition().unwrap();
    assert_eq!(GenesisPillarInfo::from(p_def), *p);

    let t = cfg.token_config.as_ref().unwrap().tokens[0]
        .as_ref()
        .unwrap();
    let t_def = t.try_to_definition().unwrap();
    assert_eq!(GenesisTokenInfo::from(t_def), *t);

    let f = cfg.plasma_config.as_ref().unwrap().fusions[0]
        .as_ref()
        .unwrap();
    let f_def = f.try_to_definition().unwrap();
    assert_eq!(GenesisFusionInfo::from(f_def), *f);

    let s = cfg.swap_config.as_ref().unwrap().entries[0]
        .as_ref()
        .unwrap();
    let s_def = s.try_to_definition().unwrap();
    assert_eq!(GenesisSwapAssets::from(s_def), *s);
}

#[test]
fn test_devnet_sporks_seeded_in_chain_init() {
    use std::sync::Arc;
    use zenon_chain::Chain;
    use zenon_common::types::SPORK_CONTRACT;
    use zenon_store::{StoreConfig, VersionedStore};

    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("devnet_genesis.json");
    let gen = read_genesis_config_from_file(&fixture).unwrap().unwrap();

    let dir = TestDir::new().unwrap();
    let store = VersionedStore::open_mem(dir.path(), StoreConfig::default()).unwrap();
    let ch = Chain::new(
        store,
        dir.path().to_string_lossy(),
        false,
        Some(Arc::clone(&gen)),
    );
    ch.init().unwrap();

    let mom_store = ch.get_frontier_momentum_store().unwrap();
    let spork_blk = mom_store
        .get_frontier_account_block(SPORK_CONTRACT)
        .unwrap()
        .expect("devnet spork contract genesis block");
    assert_eq!(spork_blk.height, 1);

    let sporks = mom_store.get_all_defined_sporks().unwrap();
    assert_eq!(sporks.len(), 5);

    ch.stop().unwrap();
}

// ============================================================================
// Go encoding/json differential parity tests (F3 classes a–f)
// ============================================================================

#[test]
fn test_go_json_case_insensitive_and_unicode_fold_keys() {
    use crate::config::decode_genesis_config_json;

    let addr1 = "z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg";
    let addr2 = "z1qxemdeddedxplasmaxxxxxxxxxxxxxxxxsctrp";
    let addr3 = "z1qxemdeddedxsp0rkxxxxxxxxxxxxxxxx956u48";
    let zts_z = "zts1znnxxxxxxxxxxxxx9z4ulx";
    let hash1 = "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20";

    // Lowercase, uppercase, \uXXXX-escaped ASCII, and Unicode SimpleFold (U+212A K -> k,
    // U+017F ſ -> s) keys in both escaped and raw UTF-8 forms across all structs.
    let json = format!(
        "{{\
            \"\\u0043hainidentifier\":7,\
            \"EXTRADATA\":\"hi\",\
            \"gene\\u017fi\\u017ftime\\u017ftamp\\u017fec\":123,\
            \"spor\\u212aaddress\":\"{addr1}\",\
            \"pillarconfig\":{{\
                \"pillar\u{017f}\":[{{\
                    \"NAME\":\"p1\",\
                    \"blockproducingaddress\":\"{addr1}\",\
                    \"rewardwithdrawaddress\":\"{addr2}\",\
                    \"sta\u{212a}eaddress\":\"{addr3}\",\
                    \"AMOUNT\":100,\
                    \"registrationtime\":1,\
                    \"revo\u{212a}etime\":2,\
                    \"giveblockrewardpercentage\":3,\
                    \"givedelegaterewardpercentage\":4,\
                    \"pillartype\":1\
                }}],\
                \"delegation\u{017f}\":[{{\"bac\u{212a}er\":\"{addr2}\",\"name\":\"p1\"}}],\
                \"legacyentrie\u{017f}\":[{{\"pillarcount\":2,\"\u{212a}eyidhash\":\"{hash1}\"}}]\
            }},\
            \"to\u{212a}enconfig\":{{\
                \"to\u{212a}ens\":[{{\
                    \"OWNER\":\"{addr1}\",\
                    \"tokenname\":\"Z\",\
                    \"tokensymbol\":\"Z\",\
                    \"tokendomain\":\"d\",\
                    \"totalsupply\":10,\
                    \"maxsupply\":20,\
                    \"decimal\u{017f}\":8,\
                    \"i\u{017f}mintable\":true,\
                    \"isburnable\":false,\
                    \"isutility\":true,\
                    \"tokenstandard\":\"{zts_z}\"\
                }}]\
            }},\
            \"plasmaconfig\":{{\
                \"fu\u{017f}ion\u{017f}\":[{{\
                    \"owner\":\"{addr1}\",\
                    \"id\":\"{hash1}\",\
                    \"amount\":50,\
                    \"withdrawheight\":99,\
                    \"beneficiaryaddress\":\"{addr2}\"\
                }}]\
            }},\
            \"\u{017f}wapconfig\":{{\
                \"entrie\u{017f}\":[{{\"keyidha\u{017f}h\":\"{hash1}\",\"znn\":1,\"q\u{017f}r\":2}}]\
            }},\
            \"spor\\u212aconfig\":{{\
                \"spor\\u212as\":[{{\
                    \"id\":\"{hash1}\",\
                    \"name\":\"s1\",\
                    \"description\":\"desc\",\
                    \"activated\":true,\
                    \"enforcementheight\":42\
                }}]\
            }},\
            \"genesisbloc\\u212as\":{{\
                \"bloc\\u212as\":[{{\
                    \"address\":\"{addr2}\",\
                    \"balanceli\u{017f}t\":{{\"{zts_z}\":100}}\
                }}]\
            }},\
            \"\u{0421}hainIdentifier\":999,\
            \"SporkAddre\u{00df}\":\"ignored-non-folding-eszett\"\
        }}"
    );

    let cfg = decode_genesis_config_json(json.as_bytes()).unwrap();
    assert_eq!(cfg.chain_identifier, 7); // Cyrillic Es key did NOT match ChainIdentifier
    assert_eq!(cfg.extra_data, "hi");
    assert_eq!(cfg.genesis_timestamp_sec, 123);
    assert_eq!(cfg.spork_address, Some(Address::parse_panic(addr1)));
    assert_eq!(
        cfg.pillar_config.as_ref().unwrap().pillars[0]
            .as_ref()
            .unwrap()
            .stake_address,
        Address::parse_panic(addr3)
    );
    assert_eq!(
        cfg.pillar_config.as_ref().unwrap().delegations[0]
            .as_ref()
            .unwrap()
            .backer,
        Address::parse_panic(addr2)
    );
    assert_eq!(
        cfg.pillar_config.as_ref().unwrap().legacy_entries[0]
            .as_ref()
            .unwrap()
            .pillar_count,
        2
    );
    assert_eq!(
        cfg.token_config.as_ref().unwrap().tokens[0]
            .as_ref()
            .unwrap()
            .decimals,
        8
    );
    assert_eq!(
        cfg.plasma_config.as_ref().unwrap().fusions[0]
            .as_ref()
            .unwrap()
            .expiration_height,
        99
    );
    assert_eq!(
        cfg.swap_config.as_ref().unwrap().entries[0]
            .as_ref()
            .unwrap()
            .qsr,
        Some(WireInt::from_u64(2))
    );
    assert_eq!(
        cfg.spork_config.as_ref().unwrap().sporks[0]
            .as_ref()
            .unwrap()
            .enforcement_height,
        42
    );
    assert_eq!(
        cfg.genesis_blocks.as_ref().unwrap().blocks[0]
            .as_ref()
            .unwrap()
            .balance_list
            .get(&ZNN_TOKEN_STANDARD),
        Some(&Some(WireInt::from_u64(100)))
    );

    // Full devnet fixture with case-folded and Kelvin-folded keys decodes identically and passes check_genesis.
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("devnet_genesis.json");
    let raw = std::fs::read_to_string(&fixture).unwrap();
    let expected = decode_genesis_config_json(raw.as_bytes()).unwrap();
    let mutated = raw
        .replace("\"ChainIdentifier\"", "\"chainidentifier\"")
        .replace("\"SporkConfig\"", "\"Spor\\u212aConfig\"");
    let actual = decode_genesis_config_json(mutated.as_bytes()).unwrap();
    assert_eq!(actual, expected);
    check_genesis(Some(&actual)).unwrap();
}

#[test]
fn test_go_json_duplicate_keys_and_merging() {
    use crate::config::decode_genesis_config_json;

    let addr1 = "z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg";
    let zts_z = "zts1znnxxxxxxxxxxxxx9z4ulx";
    let zts_q = "zts1qsrxxxxxxxxxxxxxmrhjll";
    let hash1 = "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20";

    // Last wins for exact & mixed-case duplicate scalars regardless of exact vs folded order.
    let c1 = decode_genesis_config_json(br#"{"ChainIdentifier":100,"chainidentifier":6}"#).unwrap();
    assert_eq!(c1.chain_identifier, 6);
    let c2 = decode_genesis_config_json(br#"{"chainidentifier":6,"ChainIdentifier":100}"#).unwrap();
    assert_eq!(c2.chain_identifier, 100);

    // `null` on value fields is a no-op (preserves prior value); `null` on pointer fields clears.
    let c3 = decode_genesis_config_json(
        format!(
            r#"{{
                "ChainIdentifier":42,"chainidentifier":null,
                "ExtraData":"keep","extradata":null,
                "GenesisTimestampSec":99,"genesistimestampsec":null,
                "SporkAddress":"{addr1}","sporkaddress":null,
                "SporkConfig":{{"Sporks":[{{"id":"{hash1}","ID":null,"activated":true,"ACTIVATED":null,"enforcementHeight":7,"ENFORCEMENTHEIGHT":null}}]}},
                "TokenConfig":{{"Tokens":[{{"tokenStandard":"{zts_z}","TOKENSTANDARD":null,"decimals":8,"DECIMALS":null}}]}},
                "SwapConfig":{{"Entries":[{{"znn":100,"ZNN":null,"qsr":200,"QSR":300}}]}}
            }}"#
        )
        .as_bytes(),
    )
    .unwrap();
    assert_eq!(c3.chain_identifier, 42);
    assert_eq!(c3.extra_data, "keep");
    assert_eq!(c3.genesis_timestamp_sec, 99);
    assert_eq!(c3.spork_address, None);
    let sp = c3.spork_config.as_ref().unwrap().sporks[0]
        .as_ref()
        .unwrap();
    assert_eq!(sp.id, Hash::from_hex_panic(hash1));
    assert!(sp.activated);
    assert_eq!(sp.enforcement_height, 7);
    let tk = c3.token_config.as_ref().unwrap().tokens[0]
        .as_ref()
        .unwrap();
    assert_eq!(tk.token_standard, ZNN_TOKEN_STANDARD);
    assert_eq!(tk.decimals, 8);
    let sw = c3.swap_config.as_ref().unwrap().entries[0]
        .as_ref()
        .unwrap();
    assert_eq!(sw.znn, None);
    assert_eq!(sw.qsr, Some(WireInt::from_u64(300)));

    // Pointer-to-struct merges across duplicate keys; `{}` preserves; `null` clears.
    let c4 = decode_genesis_config_json(
        format!(
            r#"{{
                "PillarConfig":{{"Pillars":[{{"Name":"p1","Amount":10}}]}},
                "pillarconfig":{{"Delegations":[{{"Backer":"{addr1}","Name":"p1"}}]}},
                "SporkConfig":{{"Sporks":[{{"name":"s1"}}]}},
                "sporkconfig":{{}},
                "TokenConfig":{{"Tokens":[{{"decimals":8}}]}},
                "tokenconfig":null
            }}"#
        )
        .as_bytes(),
    )
    .unwrap();
    let pc = c4.pillar_config.as_ref().unwrap();
    assert_eq!(pc.pillars.len(), 1);
    assert_eq!(pc.delegations.len(), 1);
    assert_eq!(c4.spork_config.as_ref().unwrap().sporks.len(), 1);
    assert!(c4.token_config.is_none());

    // Slice merges elements in place, truncates when shorter, replaces elem with null, clears on [] / null.
    let c5 = decode_genesis_config_json(
        format!(
            r#"{{
                "SporkConfig":{{
                    "Sporks":[{{"id":"{hash1}","name":"a","activated":true,"enforcementHeight":9}},{{"name":"drop"}}],
                    "sporks":[{{"name":"b"}}]
                }}
            }}"#
        )
        .as_bytes(),
    )
    .unwrap();
    let sporks = &c5.spork_config.as_ref().unwrap().sporks;
    assert_eq!(sporks.len(), 1);
    let sp0 = sporks[0].as_ref().unwrap();
    assert_eq!(sp0.id, Hash::from_hex_panic(hash1));
    assert_eq!(sp0.name.as_str(), Ok("b"));
    assert!(sp0.activated);
    assert_eq!(sp0.enforcement_height, 9);

    let c5_null_elem =
        decode_genesis_config_json(br#"{"SporkConfig":{"Sporks":[{"name":"a"}],"sporks":[null]}}"#)
            .unwrap();
    assert_eq!(c5_null_elem.spork_config.unwrap().sporks, vec![None]);

    let c5_empty =
        decode_genesis_config_json(br#"{"SporkConfig":{"Sporks":[{"name":"a"}],"sporks":[]}}"#)
            .unwrap();
    assert!(c5_empty.spork_config.unwrap().sporks.is_empty());

    // Map (`BalanceList`) merges across duplicate keys, overwrites matching key, sets None on null value,
    // preserves on `{}`, and clears on `null`.
    let c6 = decode_genesis_config_json(
        format!(
            r#"{{
                "GenesisBlocks":{{
                    "Blocks":[
                        {{
                            "Address":"{addr1}",
                            "BalanceList":{{"{zts_z}":10}},
                            "balancelist":{{"{zts_q}":20,"{zts_z}":25}},
                            "BALANCELIST":{{}}
                        }},
                        {{
                            "BalanceList":{{"{zts_z}":10,"{zts_z}":null}}
                        }},
                        {{
                            "BalanceList":{{"{zts_z}":10}},
                            "balancelist":null
                        }}
                    ]
                }}
            }}"#
        )
        .as_bytes(),
    )
    .unwrap();
    let blks = &c6.genesis_blocks.as_ref().unwrap().blocks;
    let b0 = &blks[0].as_ref().unwrap().balance_list;
    assert_eq!(
        b0.get(&ZNN_TOKEN_STANDARD),
        Some(&Some(WireInt::from_u64(25)))
    );
    assert_eq!(
        b0.get(&QSR_TOKEN_STANDARD),
        Some(&Some(WireInt::from_u64(20)))
    );
    let b1 = &blks[1].as_ref().unwrap().balance_list;
    assert_eq!(b1.get(&ZNN_TOKEN_STANDARD), Some(&None));
    let b2 = &blks[2].as_ref().unwrap().balance_list;
    assert!(b2.is_empty());

    // Error on an earlier duplicate key is NOT masked by a later valid duplicate key (and vice versa).
    assert_eq!(
        decode_genesis_config_json(br#"{"ChainIdentifier":"bad","ChainIdentifier":1}"#)
            .unwrap_err(),
        GenesisError::InvalidGenesisJson
    );
    assert_eq!(
        decode_genesis_config_json(br#"{"ChainIdentifier":1,"ChainIdentifier":"bad"}"#)
            .unwrap_err(),
        GenesisError::InvalidGenesisJson
    );
}

#[test]
fn test_go_json_negative_zero_and_numeric_bounds() {
    use crate::config::decode_genesis_config_json;

    let zts_z = "zts1znnxxxxxxxxxxxxx9z4ulx";

    // `-0` is ACCEPTED on all signed `int64` and `*big.Int` fields (decodes to 0).
    let ok_neg0 = decode_genesis_config_json(
        format!(
            r#"{{
                "GenesisTimestampSec":-0,
                "PillarConfig":{{"Pillars":[{{"Amount":-0,"RegistrationTime":-0,"RevokeTime":-0}}]}},
                "TokenConfig":{{"Tokens":[{{"totalSupply":-0,"maxSupply":-0}}]}},
                "PlasmaConfig":{{"Fusions":[{{"amount":-0}}]}},
                "SwapConfig":{{"Entries":[{{"znn":-0,"qsr":-0}}]}},
                "GenesisBlocks":{{"Blocks":[{{"BalanceList":{{"{zts_z}":-0}}}}]}}
            }}"#
        )
        .as_bytes(),
    )
    .unwrap();
    assert_eq!(ok_neg0.genesis_timestamp_sec, 0);
    let p = ok_neg0.pillar_config.as_ref().unwrap().pillars[0]
        .as_ref()
        .unwrap();
    assert_eq!(p.amount, Some(WireInt::zero()));
    assert_eq!(p.registration_time, 0);
    assert_eq!(p.revoke_time, 0);
    let t = ok_neg0.token_config.as_ref().unwrap().tokens[0]
        .as_ref()
        .unwrap();
    assert_eq!(t.total_supply, Some(WireInt::zero()));
    assert_eq!(t.max_supply, Some(WireInt::zero()));
    assert_eq!(
        ok_neg0.plasma_config.as_ref().unwrap().fusions[0]
            .as_ref()
            .unwrap()
            .amount,
        Some(WireInt::zero())
    );
    let sw = ok_neg0.swap_config.as_ref().unwrap().entries[0]
        .as_ref()
        .unwrap();
    assert_eq!(sw.znn, Some(WireInt::zero()));
    assert_eq!(sw.qsr, Some(WireInt::zero()));
    assert_eq!(
        ok_neg0.genesis_blocks.as_ref().unwrap().blocks[0]
            .as_ref()
            .unwrap()
            .balance_list
            .get(&ZNN_TOKEN_STANDARD),
        Some(&Some(WireInt::zero()))
    );

    // `-0` is REJECTED on all unsigned `uint64` and `uint8` fields (matching Go strconv.ParseUint).
    for rejected in [
        r#"{"ChainIdentifier":-0}"#,
        r#"{"PillarConfig":{"Pillars":[{"GiveBlockRewardPercentage":-0}]}}"#,
        r#"{"PillarConfig":{"Pillars":[{"GiveDelegateRewardPercentage":-0}]}}"#,
        r#"{"PillarConfig":{"Pillars":[{"PillarType":-0}]}}"#,
        r#"{"PillarConfig":{"LegacyEntries":[{"pillarCount":-0}]}}"#,
        r#"{"TokenConfig":{"Tokens":[{"decimals":-0}]}}"#,
        r#"{"PlasmaConfig":{"Fusions":[{"withdrawHeight":-0}]}}"#,
        r#"{"SporkConfig":{"Sporks":[{"enforcementHeight":-0}]}}"#,
        // Floats, exponents, quoted ints, and integer overflows are rejected.
        r#"{"ChainIdentifier":1.0}"#,
        r#"{"ChainIdentifier":1e2}"#,
        r#"{"GenesisTimestampSec":0.0}"#,
        r#"{"GenesisTimestampSec":1e0}"#,
        r#"{"SwapConfig":{"Entries":[{"znn":1.0}]}}"#,
        r#"{"SwapConfig":{"Entries":[{"znn":1e2}]}}"#,
        r#"{"SwapConfig":{"Entries":[{"znn":"10"}]}}"#,
        r#"{"ChainIdentifier":18446744073709551616}"#,
        r#"{"GenesisTimestampSec":9223372036854775808}"#,
        r#"{"GenesisTimestampSec":-9223372036854775809}"#,
        r#"{"TokenConfig":{"Tokens":[{"decimals":256}]}}"#,
    ] {
        assert_eq!(
            decode_genesis_config_json(rejected.as_bytes()).unwrap_err(),
            GenesisError::InvalidGenesisJson,
            "expected InvalidGenesisJson for `{rejected}`"
        );
    }

    // Boundary u64/i64/u8, arbitrary-precision BigInt, and huge exponent in unknown field succeed.
    let bounds = decode_genesis_config_json(
        br#"{
            "ChainIdentifier":18446744073709551615,
            "GenesisTimestampSec":-9223372036854775808,
            "TokenConfig":{"Tokens":[{"decimals":255}]},
            "SwapConfig":{"Entries":[{"znn":99999999999999999999999999999999999999999999999999999999999999999999999999999999,"qsr":-42}]},
            "unknown_huge":1e9999
        }"#,
    )
    .unwrap();
    assert_eq!(bounds.chain_identifier, u64::MAX);
    assert_eq!(bounds.genesis_timestamp_sec, i64::MIN);
    assert_eq!(
        bounds.token_config.unwrap().tokens[0]
            .as_ref()
            .unwrap()
            .decimals,
        255
    );
    assert_eq!(
        bounds.swap_config.unwrap().entries[0].as_ref().unwrap().qsr,
        Some(WireInt::from_i64(-42))
    );
}

#[test]
fn test_go_json_invalid_utf8_and_lone_surrogates() {
    use crate::config::decode_genesis_config_json;

    // Lone UTF-16 surrogates replaced with U+FFFD; valid surrogate pairs combined; escaped NUL ok.
    let cases: &[(&[u8], &str)] = &[
        (br#"{"ExtraData":"\ud800"}"#, "\u{FFFD}"),
        (br#"{"ExtraData":"\udbff"}"#, "\u{FFFD}"),
        (br#"{"ExtraData":"\udc00"}"#, "\u{FFFD}"),
        (br#"{"ExtraData":"\udfff"}"#, "\u{FFFD}"),
        (br#"{"ExtraData":"\ud800\u0041"}"#, "\u{FFFD}A"),
        (br#"{"ExtraData":"\ud800x"}"#, "\u{FFFD}x"),
        (br#"{"ExtraData":"\udc00\ud800"}"#, "\u{FFFD}\u{FFFD}"),
        (
            br#"{"ExtraData":"\ud800\ud83d\ude00"}"#,
            "\u{FFFD}\u{1F600}",
        ),
        (br#"{"ExtraData":"\ud83d\ude00"}"#, "\u{1F600}"),
        (
            br#"{"ExtraData":"\u0000\u001f\b\f\n\r\t\/\\\""}"#,
            "\u{0000}\u{001F}\u{0008}\u{000C}\n\r\t/\\\"",
        ),
        // Invalid raw UTF-8 bytes replaced 1-to-1 per invalid byte (matching Go utf8.DecodeRune).
        (b"{\"ExtraData\":\"\xff\"}", "\u{FFFD}"),
        (b"{\"ExtraData\":\"\xff\xfe\"}", "\u{FFFD}\u{FFFD}"),
        (b"{\"ExtraData\":\"\xc2\"}", "\u{FFFD}"),
        (b"{\"ExtraData\":\"\xe2\x82\"}", "\u{FFFD}\u{FFFD}"),
        (b"{\"ExtraData\":\"\xe2\x82\\n\"}", "\u{FFFD}\u{FFFD}\n"),
        (
            b"{\"ExtraData\":\"\xf0\x9f\x98\"}",
            "\u{FFFD}\u{FFFD}\u{FFFD}",
        ),
        (
            b"{\"ExtraData\":\"\xed\xa0\x80\"}",
            "\u{FFFD}\u{FFFD}\u{FFFD}",
        ),
        (b"{\"ExtraData\":\"\xc0\x80\"}", "\u{FFFD}\u{FFFD}"),
        // Raw DEL (0x7f) is >= 0x20 and permitted in Go JSON strings.
        (b"{\"ExtraData\":\"\x7f\"}", "\x7f"),
    ];
    for &(input, expected) in cases {
        let cfg = decode_genesis_config_json(input).unwrap_or_else(|e| {
            panic!("expected Ok for {:?}, got {e:?}", input);
        });
        assert_eq!(cfg.extra_data, expected, "mismatch for {:?}", input);
    }

    // Invalid raw UTF-8 in unknown keys/values and in GoString fields succeeds.
    let cfg_unknown =
        decode_genesis_config_json(b"{\"\xff\xfe\":1,\"u\":\"\xe2\x82\",\"SporkConfig\":{\"Sporks\":[{\"name\":\"a\xe2\x82b\",\"description\":\"\\ud800\"}]}}")
            .unwrap();
    let sp = cfg_unknown.spork_config.unwrap().sporks[0].clone().unwrap();
    assert_eq!(sp.name.as_str(), Ok("a\u{FFFD}\u{FFFD}b"));
    assert_eq!(sp.description.as_str(), Ok("\u{FFFD}"));

    // Raw control bytes 0x00..=0x1f and invalid escapes are rejected everywhere.
    for ctrl in 0x00u8..=0x1f {
        let mut raw = b"{\"ExtraData\":\"".to_vec();
        raw.push(ctrl);
        raw.extend_from_slice(b"\"}");
        assert_eq!(
            decode_genesis_config_json(&raw).unwrap_err(),
            GenesisError::InvalidGenesisJson,
            "expected InvalidGenesisJson for raw control byte 0x{ctrl:02x}"
        );
    }
    for bad in [
        &b"{\"u\":\"\x07\"}"[..],
        br#"{"ExtraData":"\a"}"#,
        br#"{"ExtraData":"\'"}"#,
        br#"{"ExtraData":"\u123g"}"#,
        br#"{"SporkAddress":"\ud800"}"#,
    ] {
        assert_eq!(
            decode_genesis_config_json(bad).unwrap_err(),
            GenesisError::InvalidGenesisJson
        );
    }
}

#[test]
fn test_go_json_strict_container_types_and_stream_boundaries() {
    use crate::config::decode_genesis_config_json;

    // Structs and maps strictly reject JSON arrays and scalars; slices strictly reject objects/strings.
    for bad in [
        r#"[]"#,
        r#"123"#,
        r#""abc""#,
        r#"true"#,
        r#"false"#,
        r#"{"PillarConfig":[]}"#,
        r#"{"TokenConfig":[]}"#,
        r#"{"PlasmaConfig":[]}"#,
        r#"{"SwapConfig":[]}"#,
        r#"{"SporkConfig":[]}"#,
        r#"{"GenesisBlocks":[]}"#,
        r#"{"SporkConfig":{"Sporks":[[]]}}"#,
        r#"{"PillarConfig":{"Pillars":[[]]}}"#,
        r#"{"PillarConfig":{"Delegations":[[]]}}"#,
        r#"{"PillarConfig":{"LegacyEntries":[[]]}}"#,
        r#"{"TokenConfig":{"Tokens":[[]]}}"#,
        r#"{"PlasmaConfig":{"Fusions":[[]]}}"#,
        r#"{"SwapConfig":{"Entries":[[]]}}"#,
        r#"{"GenesisBlocks":{"Blocks":[[]]}}"#,
        r#"{"SporkConfig":{"Sporks":{}}}"#,
        r#"{"SporkConfig":{"Sporks":"abc"}}"#,
        r#"{"GenesisBlocks":{"Blocks":[{"BalanceList":[]}]}}"#,
        r#"{"GenesisBlocks":{"Blocks":[{"BalanceList":123}]}}"#,
        r#"{"SporkAddress":[]}"#,
        r#"{"SporkAddress":{}}"#,
        r#"{"SporkAddress":123}"#,
        r#"123garbage"#,
    ] {
        assert_eq!(
            decode_genesis_config_json(bad.as_bytes()).unwrap_err(),
            GenesisError::InvalidGenesisJson,
            "expected InvalidGenesisJson for `{bad}`"
        );
    }

    // UTF-8 BOM prefix is rejected as syntax error.
    assert_eq!(
        decode_genesis_config_json(b"\xef\xbb\xbf{}").unwrap_err(),
        GenesisError::InvalidGenesisJson
    );

    // Go json.NewDecoder stops after the first top-level JSON value (ignoring trailing bytes).
    let trailed = decode_genesis_config_json(br#"{"ChainIdentifier":5}trailing-garbage"#).unwrap();
    assert_eq!(trailed.chain_identifier, 5);
    assert_eq!(
        decode_genesis_config_json(b"nullgarbage").unwrap(),
        GenesisConfig::default()
    );

    // Phase 1 runs before Phase 2: earlier type error followed by EOF yields IncompleteGenesisJson,
    // while earlier syntax error followed by EOF yields InvalidGenesisJson.
    assert_eq!(
        decode_genesis_config_json(br#"{"ChainIdentifier":"bad""#).unwrap_err(),
        GenesisError::IncompleteGenesisJson
    );
    assert_eq!(
        decode_genesis_config_json(br#"{"ChainIdentifier":]"#).unwrap_err(),
        GenesisError::InvalidGenesisJson
    );
}

#[test]
fn test_go_json_max_nesting_depth_10000() {
    use crate::config::decode_genesis_config_json;

    let make_arr_in_obj = |open_brackets: usize, close: bool| -> Vec<u8> {
        let mut buf = Vec::with_capacity(6 + 2 * open_brackets + 1);
        buf.extend_from_slice(br#"{"x":"#);
        buf.resize(buf.len() + open_brackets, b'[');
        if close {
            buf.resize(buf.len() + open_brackets, b']');
            buf.push(b'}');
        }
        buf
    };

    // Depth 10,000 (`{` + 9,999 `[`) succeeds without stack overflow; depth 10,001 fails.
    decode_genesis_config_json(&make_arr_in_obj(9_999, true)).unwrap();
    assert_eq!(
        decode_genesis_config_json(&make_arr_in_obj(10_000, true)).unwrap_err(),
        GenesisError::InvalidGenesisJson
    );

    // Truncated at depth 10,000 -> IncompleteGenesisJson; truncated at depth 10,001 -> InvalidGenesisJson.
    assert_eq!(
        decode_genesis_config_json(&make_arr_in_obj(9_999, false)).unwrap_err(),
        GenesisError::IncompleteGenesisJson
    );
    assert_eq!(
        decode_genesis_config_json(&make_arr_in_obj(10_000, false)).unwrap_err(),
        GenesisError::InvalidGenesisJson
    );

    // Nested object depth 10,000 ok vs 10,001 invalid.
    let mut obj_10000 = Vec::new();
    for _ in 0..10_000 {
        obj_10000.extend_from_slice(br#"{"a":"#);
    }
    obj_10000.push(b'0');
    obj_10000.resize(obj_10000.len() + 10_000, b'}');
    decode_genesis_config_json(&obj_10000).unwrap();

    let mut obj_10001 = Vec::new();
    for _ in 0..10_001 {
        obj_10001.extend_from_slice(br#"{"a":"#);
    }
    obj_10001.push(b'0');
    obj_10001.resize(obj_10001.len() + 10_001, b'}');
    assert_eq!(
        decode_genesis_config_json(&obj_10001).unwrap_err(),
        GenesisError::InvalidGenesisJson
    );

    // Depth counted cumulatively inside nested known structs (4 open delimiters + 9,996 `[` = 10,000).
    let mut nested_ok = br#"{"SporkConfig":{"Sporks":[{"u":"#.to_vec();
    nested_ok.resize(nested_ok.len() + 9_996, b'[');
    nested_ok.resize(nested_ok.len() + 9_996, b']');
    nested_ok.extend_from_slice(br#"}]}}"#);
    decode_genesis_config_json(&nested_ok).unwrap();

    let mut nested_err = br#"{"SporkConfig":{"Sporks":[{"u":"#.to_vec();
    nested_err.resize(nested_err.len() + 9_997, b'[');
    nested_err.resize(nested_err.len() + 9_997, b']');
    nested_err.extend_from_slice(br#"}]}}"#);
    assert_eq!(
        decode_genesis_config_json(&nested_err).unwrap_err(),
        GenesisError::InvalidGenesisJson
    );

    // Top-level array depth 10,000 complete -> InvalidGenesisJson, truncated -> IncompleteGenesisJson,
    // depth 10,001 truncated -> InvalidGenesisJson.
    let mut top_arr_10000 = vec![b'['; 10_000];
    assert_eq!(
        decode_genesis_config_json(&top_arr_10000).unwrap_err(),
        GenesisError::IncompleteGenesisJson
    );
    top_arr_10000.resize(20_000, b']');
    assert_eq!(
        decode_genesis_config_json(&top_arr_10000).unwrap_err(),
        GenesisError::InvalidGenesisJson
    );
    assert_eq!(
        decode_genesis_config_json(&vec![b'['; 10_001]).unwrap_err(),
        GenesisError::InvalidGenesisJson
    );
}

#[test]
fn test_go_json_slice_backing_array_retention_across_shrink_regrow() {
    use crate::config::decode_genesis_config_json;

    // 1. Exact Fable 5.2 mock_genesis regression: appending `,"Pillars":[{}],"Pillars":[{},{},{}]`
    //    after original `Pillars` retains slots [1] & [2] across the shrink-to-1 and regrow-to-3,
    //    producing the exact same genesis momentum hash as unmodified mock genesis.
    let base_cfg = mock::embedded_genesis();
    let base_hash = new_genesis(base_cfg).get_genesis_momentum().hash;
    let base_json = serde_json::to_string(base_cfg).unwrap();
    let needle = r#"],"Delegations":"#;
    assert!(
        base_json.contains(needle),
        "expected mock genesis JSON to contain `{needle}`"
    );
    let mutated_mock = base_json.replacen(
        needle,
        r#"],"Pillars":[{}],"Pillars":[{},{},{}],"Delegations":"#,
        1,
    );
    let decoded_mock = decode_genesis_config_json(mutated_mock.as_bytes()).unwrap();
    assert_eq!(decoded_mock, *base_cfg);
    check_genesis(Some(&decoded_mock)).unwrap();
    assert_eq!(
        new_genesis(&decoded_mock).get_genesis_momentum().hash,
        base_hash
    );

    // 2. Exact Fable 5.2 Sporks 3-element shrink-then-regrow with partial field merges.
    let h1 = "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20";
    let h2 = "aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899";
    let h3 = "11223344556677889900aabbccddeeff11223344556677889900aabbccddeeff";
    let sporks3_json = format!(
        r#"{{"SporkConfig":{{
            "Sporks":[
                {{"id":"{h1}","name":"s1","description":"d1","activated":true,"enforcementHeight":1}},
                {{"id":"{h2}","name":"s2","description":"d2","activated":true,"enforcementHeight":2}},
                {{"id":"{h3}","name":"s3","description":"d3","activated":false,"enforcementHeight":3}}
            ],
            "Sporks":[{{}}],
            "Sporks":[{{}},{{"description":"d2-merged"}},{{"activated":true}}]
        }}}}"#
    );
    let sporks3 = decode_genesis_config_json(sporks3_json.as_bytes())
        .unwrap()
        .spork_config
        .unwrap()
        .sporks;
    assert_eq!(sporks3.len(), 3);
    assert_eq!(sporks3[0].as_ref().unwrap().name.as_str(), Ok("s1"));
    assert_eq!(sporks3[1].as_ref().unwrap().id, Hash::from_hex_panic(h2));
    assert_eq!(sporks3[1].as_ref().unwrap().name.as_str(), Ok("s2"));
    assert_eq!(
        sporks3[1].as_ref().unwrap().description.as_str(),
        Ok("d2-merged")
    );
    assert!(sporks3[1].as_ref().unwrap().activated);
    assert_eq!(sporks3[1].as_ref().unwrap().enforcement_height, 2);
    assert_eq!(sporks3[2].as_ref().unwrap().id, Hash::from_hex_panic(h3));
    assert_eq!(sporks3[2].as_ref().unwrap().name.as_str(), Ok("s3"));
    assert!(sporks3[2].as_ref().unwrap().activated);
    assert_eq!(sporks3[2].as_ref().unwrap().enforcement_height, 3);

    // 3. Exact Fable 5.2 minimal 2-element Sporks shrink-then-regrow regression.
    let min_sporks = decode_genesis_config_json(
        br#"{"SporkConfig":{"Sporks":[{"name":"a"},{"name":"b","activated":true,"enforcementHeight":7}],"Sporks":[{}],"Sporks":[{},{}]}}"#,
    )
    .unwrap()
    .spork_config
    .unwrap()
    .sporks;
    assert_eq!(min_sporks.len(), 2);
    let sp1 = min_sporks[1].as_ref().unwrap();
    assert_eq!(sp1.name.as_str(), Ok("b"));
    assert!(sp1.activated);
    assert_eq!(sp1.enforcement_height, 7);

    // 4. Repeated parent `SporkConfig` keys shrinking then regrowing `Sporks` also retain slots,
    //    while parent `SporkConfig: null` resets them.
    let parent_rep = decode_genesis_config_json(
        br#"{"SporkConfig":{"Sporks":[{"name":"a"},{"name":"b","activated":true,"enforcementHeight":7}]},"SporkConfig":{"Sporks":[{}]},"sporkconfig":{"Sporks":[{},{}]}}"#,
    )
    .unwrap()
    .spork_config
    .unwrap()
    .sporks;
    assert_eq!(parent_rep.len(), 2);
    let pr1 = parent_rep[1].as_ref().unwrap();
    assert_eq!(pr1.name.as_str(), Ok("b"));
    assert!(pr1.activated);
    assert_eq!(pr1.enforcement_height, 7);

    let parent_null_reset = decode_genesis_config_json(
        br#"{"SporkConfig":{"Sporks":[{"name":"a"},{"name":"b","activated":true,"enforcementHeight":7}]},"SporkConfig":null,"SporkConfig":{"Sporks":[{},{}]}}"#,
    )
    .unwrap()
    .spork_config
    .unwrap()
    .sporks;
    assert_eq!(parent_null_reset[1].as_ref().unwrap().name.as_str(), Ok(""));
    assert!(!parent_null_reset[1].as_ref().unwrap().activated);

    // 5. `[]` and `null` reset backing slots completely, while `[null]` clears only slot 0
    //    and leaves slot 1 intact for a subsequent regrow.
    let reset_empty = decode_genesis_config_json(
        br#"{"SporkConfig":{"Sporks":[{"name":"a"},{"name":"b","activated":true}],"Sporks":[],"Sporks":[{},{}]}}"#,
    )
    .unwrap()
    .spork_config
    .unwrap()
    .sporks;
    assert_eq!(reset_empty[0].as_ref().unwrap().name.as_str(), Ok(""));
    assert_eq!(reset_empty[1].as_ref().unwrap().name.as_str(), Ok(""));
    assert!(!reset_empty[1].as_ref().unwrap().activated);

    let reset_null = decode_genesis_config_json(
        br#"{"SporkConfig":{"Sporks":[{"name":"a"},{"name":"b","activated":true}],"Sporks":null,"Sporks":[{},{}]}}"#,
    )
    .unwrap()
    .spork_config
    .unwrap()
    .sporks;
    assert_eq!(reset_null[0].as_ref().unwrap().name.as_str(), Ok(""));
    assert_eq!(reset_null[1].as_ref().unwrap().name.as_str(), Ok(""));
    assert!(!reset_null[1].as_ref().unwrap().activated);

    let null_elem_shrink = decode_genesis_config_json(
        br#"{"SporkConfig":{"Sporks":[{"name":"a"},{"name":"b","activated":true,"enforcementHeight":7}],"Sporks":[null],"Sporks":[{},{}]}}"#,
    )
    .unwrap()
    .spork_config
    .unwrap()
    .sporks;
    assert_eq!(null_elem_shrink[0].as_ref().unwrap().name.as_str(), Ok(""));
    assert_eq!(null_elem_shrink[1].as_ref().unwrap().name.as_str(), Ok("b"));
    assert!(null_elem_shrink[1].as_ref().unwrap().activated);
    assert_eq!(null_elem_shrink[1].as_ref().unwrap().enforcement_height, 7);

    // 6. GenesisBlocks `Blocks` retains Address + BalanceList map across shrink-then-regrow.
    let addr1 = "z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg";
    let addr2 = "z1qxemdeddedxplasmaxxxxxxxxxxxxxxxxsctrp";
    let zts_z = "zts1znnxxxxxxxxxxxxx9z4ulx";
    let blocks_ret = decode_genesis_config_json(
        format!(
            r#"{{"GenesisBlocks":{{
                "Blocks":[{{"Address":"{addr1}","BalanceList":{{"{zts_z}":10}}}},{{"Address":"{addr2}","BalanceList":{{"{zts_z}":99}}}}],
                "Blocks":[{{}}],
                "Blocks":[{{}},{{}}]
            }}}}"#
        )
        .as_bytes(),
    )
    .unwrap()
    .genesis_blocks
    .unwrap()
    .blocks;
    assert_eq!(blocks_ret.len(), 2);
    let blk1 = blocks_ret[1].as_ref().unwrap();
    assert_eq!(blk1.address, Address::parse_panic(addr2));
    assert_eq!(
        blk1.balance_list.get(&ZNN_TOKEN_STANDARD),
        Some(&Some(WireInt::from_u64(99)))
    );
}

#[test]
fn prop_check_genesis_fusion_amount_classification_and_json_roundtrip() {
    use crate::config::decode_genesis_config_json;
    use zenon_testkit::{check_prop_with, PropConfig};

    check_prop_with(
        "genesis_fusion_amount_classification",
        PropConfig::default().cases(128),
        |gen| -> Result<(), String> {
            let mode = gen.range_u64(0..=4);
            let mut g = valid_check_config();
            match mode {
                0 => {
                    // Valid multiple of COST_PER_FUSION_UNIT >= FUSE_MIN_AMOUNT.
                    let units = gen.range_u64(10..=10_000);
                    let amt = WireInt::from_u64(units * COST_PER_FUSION_UNIT);
                    set_fusion(&mut g, amt);
                    check_genesis(Some(&g)).map_err(|e| format!("valid fusion rejected: {e:?}"))?;
                    let raw = serde_json::to_vec(&g).unwrap();
                    let decoded = decode_genesis_config_json(&raw)
                        .map_err(|e| format!("go_json decode failed: {e:?}"))?;
                    if decoded != g {
                        return Err("go_json roundtrip mismatch".into());
                    }
                }
                1 => {
                    // Below FUSE_MIN_AMOUNT (0..10 whole units).
                    let units = gen.range_u64(0..=9);
                    set_fusion(&mut g, WireInt::from_u64(units * COST_PER_FUSION_UNIT));
                    let err = check_genesis(Some(&g))
                        .err()
                        .ok_or("expected InvalidFusionAmount below min")?;
                    if !err.is(GenesisErrorKind::InvalidFusionAmount) {
                        return Err(format!("expected InvalidFusionAmount, got {err:?}"));
                    }
                }
                2 => {
                    // Non-zero remainder modulo COST_PER_FUSION_UNIT.
                    let units = gen.range_u64(10..=1_000);
                    let rem = gen.range_u64(1..=(COST_PER_FUSION_UNIT - 1));
                    set_fusion(
                        &mut g,
                        WireInt::from_u64(units * COST_PER_FUSION_UNIT + rem),
                    );
                    let err = check_genesis(Some(&g))
                        .err()
                        .ok_or("expected InvalidFusionAmount for non-multiple")?;
                    if !err.is(GenesisErrorKind::InvalidFusionAmount) {
                        return Err(format!("expected InvalidFusionAmount, got {err:?}"));
                    }
                }
                3 => {
                    // Negative fusion amount.
                    let mag = gen.range_u64(1..=1_000_000) as i64;
                    g.plasma_config.as_mut().unwrap().fusions[0]
                        .as_mut()
                        .unwrap()
                        .amount = Some(WireInt::from_i64(-mag));
                    let err = check_genesis(Some(&g))
                        .err()
                        .ok_or("expected NegativeFusion")?;
                    if !err.is(GenesisErrorKind::NegativeFusion) {
                        return Err(format!("expected NegativeFusion, got {err:?}"));
                    }
                }
                _ => {
                    // Strictly > 2^256 - 1.
                    let extra = gen.range_u64(0..=1_000);
                    set_fusion(&mut g, wire_add_u64(&wire_p256(), extra));
                    let err = check_genesis(Some(&g))
                        .err()
                        .ok_or("expected AmountOverflow")?;
                    if !err.is(GenesisErrorKind::AmountOverflow) {
                        return Err(format!("expected AmountOverflow, got {err:?}"));
                    }
                }
            }
            Ok(())
        },
    );
}
