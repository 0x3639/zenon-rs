//! Unit tests of the genesis loader, the consistency checks and the embedded and mock configs.
//! `tests/go_v1_parity.rs` compares the same code with recorded go-zenon-v1 output.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use zenon_abi::abi::GoString;
use zenon_abi::constants::{COST_PER_FUSION_UNIT, FUSE_MIN_AMOUNT, PILLAR_STAKE_AMOUNT};
use zenon_abi::definition::{LegacyPillarEntry, PlasmaVariables, LEGACY_PILLAR_TYPE};
use zenon_common::encoding::base64::decode_base64;
use zenon_common::math::U256;
use zenon_common::types::{
    Address, Hash, ZenonTokenStandard, PILLAR_CONTRACT, PLASMA_CONTRACT, QSR_TOKEN_STANDARD,
    STAKE_CONTRACT, ZNN_TOKEN_STANDARD,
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

use crate::check::check_genesis;
use crate::config::{
    decode_genesis_config_json, load_genesis_file, make_embedded_genesis_config,
    read_genesis_config_from_file, GenesisBlockConfig, GenesisBlocksConfig, GenesisConfig,
    GenesisFusionInfo, GenesisPillarInfo, GenesisSwapAssets, GenesisTokenInfo,
    PillarContractConfig, PlasmaContractConfig, SporkConfig, SwapContractConfig,
    TokenContractConfig,
};
use crate::embedded_genesis::embedded_genesis;
use crate::errors::GenesisErrorKind;
use crate::genesis::new_genesis;
use crate::mock;

// ============================================================================
// Loading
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

    let config = read_genesis_config_from_file(&genesis_file).unwrap();
    assert_eq!(
        config.get_genesis_momentum().hash.to_string(),
        EMPTY_HASH_HEX
    );
}

/// Every proper prefix of a document is refused by the syntax check, never half applied.
#[test]
fn test_partially_written_file() {
    let bytes = EMPTY_GENESIS_JSON_STR.as_bytes();
    let dir = TestDir::new().unwrap();
    let genesis_file = dir.path().join("genesis.json");
    for i in 0..bytes.len() {
        fs::write(&genesis_file, &bytes[..i]).unwrap();
        let err = load_genesis_file(&genesis_file).expect_err("prefix");
        assert_eq!(err.kind(), GenesisErrorKind::InvalidGenesisJson, "{i}");
        assert_eq!(
            err.to_string(),
            "genesis: invalid genesis JSON: jsonx: invalid JSON syntax",
            "{i}"
        );
    }
}

/// The file errors go-zenon-v1 passes on from `os.ReadFile`, and the errors of what is in it.
#[test]
fn test_genesis_file_errors() {
    let dir = TestDir::new().unwrap();
    let error = |path: &Path| read_genesis_config_from_file(path).err().unwrap();
    let write = |name: &str, text: &str| {
        let path = dir.path().join(name);
        fs::write(&path, text).unwrap();
        path
    };

    let missing = dir.path().join("does-not-exist.json");
    let err = error(&missing);
    assert_eq!(err.kind(), GenesisErrorKind::ReadFile);
    let no_name = error(Path::new(""));
    assert_eq!(no_name.kind(), GenesisErrorKind::ReadFile);
    let a_directory = error(dir.path());
    assert_eq!(a_directory.kind(), GenesisErrorKind::ReadFile);
    // Windows has other words for it.
    if cfg!(unix) {
        assert_eq!(
            err.to_string(),
            format!("open {}: no such file or directory", missing.display())
        );
        assert_eq!(no_name.to_string(), "open : no such file or directory");
        assert_eq!(
            a_directory.to_string(),
            format!("read {}: is a directory", dir.path().display())
        );
    }

    assert_eq!(
        error(&write("malformed.json", r#"{"a":"aaaa"]}"#)).kind(),
        GenesisErrorKind::InvalidGenesisJson
    );
    assert_eq!(
        error(&write("null.json", "null")).to_string(),
        "genesis: invalid genesis JSON: expected top-level JSON object"
    );
    assert_eq!(
        error(&write("empty.json", "{}")).kind(),
        GenesisErrorKind::MissingSporkAddress
    );

    // A null amount is zero, not a missing value.
    let fusion = |amount: &str| {
        let list = format!(
            r#""Fusions": [{{"owner": "z1qqv2fnc3avjg39dcste4c5lag7l42xyykjf49w", "id": "{EMPTY_HASH_HEX}", "amount": {amount}, "withdrawHeight": 0, "beneficiaryAddress": "z1qqv2fnc3avjg39dcste4c5lag7l42xyykjf49w"}}]"#
        );
        EMPTY_GENESIS_JSON_STR.replacen(r#""Fusions": []"#, &list, 1)
    };
    assert_eq!(
        error(&write("null-amount.json", &fusion("null"))).kind(),
        GenesisErrorKind::InvalidFusionAmount
    );
    assert_eq!(
        error(&write("no-balance.json", &fusion("5000000000"))).kind(),
        GenesisErrorKind::PlasmaBalanceMismatch
    );
}

// ============================================================================
// Consistency checks
// ============================================================================

fn check_user_a() -> Address {
    Address::parse_panic("z1qq6eg8n43g032hanpsfp02qcdmv7zfj3y2lt5d")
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
    pillar_bal.insert(ZNN_TOKEN_STANDARD, stake);

    let mut plasma_bal = BTreeMap::new();
    plasma_bal.insert(QSR_TOKEN_STANDARD, fused);

    let mut user_a_bal = BTreeMap::new();
    user_a_bal.insert(ZNN_TOKEN_STANDARD, U256::from_u64(100));
    user_a_bal.insert(QSR_TOKEN_STANDARD, U256::from_u64(50));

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
                amount: stake,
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
                    total_supply: stake.checked_add(U256::from_u64(100)).unwrap(),
                    max_supply: U256::from_u64(4_611_686_018_427_387_903),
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
                    total_supply: fused.checked_add(U256::from_u64(50)).unwrap(),
                    max_supply: U256::from_u64(4_611_686_018_427_387_903),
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
                amount: fused,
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
                znn: U256::from_u64(5),
                qsr: U256::from_u64(5),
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

fn set_fusion(g: &mut GenesisConfig, amount: U256) {
    g.plasma_config.as_mut().unwrap().fusions[0]
        .as_mut()
        .unwrap()
        .amount = amount;
    balances(g, 1).insert(QSR_TOKEN_STANDARD, amount);
    token(g, 1).total_supply = amount.checked_add(U256::from_u64(50)).unwrap();
}

/// Balances of genesis block `i`: PillarContract, PlasmaContract, user A.
fn balances(g: &mut GenesisConfig, i: usize) -> &mut BTreeMap<ZenonTokenStandard, U256> {
    let blocks = &mut g.genesis_blocks.as_mut().unwrap().blocks;
    &mut blocks[i].as_mut().unwrap().balance_list
}

/// Token `i`: ZNN, QSR.
fn token(g: &mut GenesisConfig, i: usize) -> &mut GenesisTokenInfo {
    let tokens = &mut g.token_config.as_mut().unwrap().tokens;
    tokens[i].as_mut().unwrap()
}

/// Sets the stake of the only pillar and keeps the balances consistent with it.
fn set_stake(g: &mut GenesisConfig, amount: U256) {
    g.pillar_config.as_mut().unwrap().pillars[0]
        .as_mut()
        .unwrap()
        .amount = amount;
    balances(g, 0).insert(ZNN_TOKEN_STANDARD, amount);
    token(g, 0).total_supply = amount.checked_add(U256::from_u64(100)).unwrap();
}

fn add_block(g: &mut GenesisConfig, address: Address, list: &[(ZenonTokenStandard, u64)]) {
    let balance_list = list
        .iter()
        .map(|&(zts, amount)| (zts, U256::from_u64(amount)))
        .collect();
    let blocks = &mut g.genesis_blocks.as_mut().unwrap().blocks;
    blocks.push(Some(GenesisBlockConfig {
        address,
        balance_list,
    }));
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
    let store = read_genesis_config_from_file(write_config(&dir, &g)).unwrap();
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

    let parsed = decode_genesis_config_json(&serde_json::to_vec(&high).unwrap()).unwrap();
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

type Mutation = (&'static str, fn(&mut GenesisConfig), GenesisErrorKind);

/// Applies each mutation to a valid config, whose first problem must then be the given one, also
/// when the config is loaded from a file.
fn assert_rejected(cases: &[Mutation]) {
    let dir = TestDir::new().unwrap();
    for &(name, mutate, want) in cases {
        let mut g = valid_check_config();
        mutate(&mut g);
        let err = check_genesis(Some(&g)).expect_err(name);
        assert_eq!(err.kind(), want, "{name}: {err}");
        let file_err = read_genesis_config_from_file(write_config(&dir, &g))
            .err()
            .expect(name);
        assert_eq!(file_err, err, "{name}");
    }
}

#[test]
fn test_check_genesis_rejects_invalid_entries() {
    use GenesisErrorKind as Kind;
    assert_rejected(&[
        (
            "duplicate address with the same token",
            |g| {
                balances(g, 2).insert(ZNN_TOKEN_STANDARD, U256::from_u64(50));
                add_block(g, check_user_a(), &[(ZNN_TOKEN_STANDARD, 50)]);
            },
            Kind::DuplicateGenesisAddress,
        ),
        (
            "duplicate address with another token",
            |g| {
                balances(g, 2).remove(&QSR_TOKEN_STANDARD);
                add_block(g, check_user_a(), &[(QSR_TOKEN_STANDARD, 50)]);
            },
            Kind::DuplicateGenesisAddress,
        ),
        (
            "duplicate address without balances",
            |g| add_block(g, check_user_a(), &[]),
            Kind::DuplicateGenesisAddress,
        ),
        (
            "missing contract balance",
            |g| {
                balances(g, 1).clear();
                token(g, 1).total_supply = U256::from_u64(50);
            },
            Kind::PlasmaBalanceMismatch,
        ),
        (
            "missing contract block",
            |g| {
                g.genesis_blocks.as_mut().unwrap().blocks.remove(0);
            },
            Kind::PillarBalanceMismatch,
        ),
        (
            "undistributed supply",
            |g| {
                balances(g, 2).insert(ZNN_TOKEN_STANDARD, U256::from_u64(99));
            },
            Kind::TokenSupplyMismatch,
        ),
        (
            "undeclared token",
            |g| {
                g.token_config.as_mut().unwrap().tokens.pop();
            },
            Kind::UndeclaredTokenStandard,
        ),
        (
            "supply above the maximum",
            |g| token(g, 0).max_supply = PILLAR_STAKE_AMOUNT,
            Kind::TokenSupplyExceedsMax,
        ),
        (
            "zero legacy slots",
            |g| {
                g.pillar_config.as_mut().unwrap().legacy_entries[0]
                    .as_mut()
                    .unwrap()
                    .pillar_count = 0;
            },
            Kind::InvalidLegacyPillar,
        ),
        (
            "non-standard pillar stake",
            |g| set_stake(g, U256::ONE),
            Kind::InvalidPillarAmount,
        ),
        (
            "pillar stake above the standard amount",
            |g| set_stake(g, PILLAR_STAKE_AMOUNT.checked_add(U256::ONE).unwrap()),
            Kind::InvalidPillarAmount,
        ),
        (
            "zero fusion",
            |g| set_fusion(g, U256::ZERO),
            Kind::InvalidFusionAmount,
        ),
        (
            "fusion below the fuse minimum",
            |g| {
                let unit = U256::from_u64(COST_PER_FUSION_UNIT);
                set_fusion(g, FUSE_MIN_AMOUNT.checked_sub(unit).unwrap());
            },
            Kind::InvalidFusionAmount,
        ),
        (
            "fusion not a whole fusion unit",
            |g| set_fusion(g, FUSE_MIN_AMOUNT.checked_add(U256::ONE).unwrap()),
            Kind::InvalidFusionAmount,
        ),
    ]);
}

#[test]
fn test_check_genesis_rejects_nil_entries() {
    use GenesisErrorKind as Kind;
    let err = check_genesis(None).unwrap_err();
    assert_eq!(err.kind(), Kind::NilGenesisConfig);

    assert_rejected(&[
        (
            "nil genesis block",
            |g| g.genesis_blocks.as_mut().unwrap().blocks[1] = None,
            Kind::NilGenesisBlock,
        ),
        (
            "nil fusion",
            |g| g.plasma_config.as_mut().unwrap().fusions[0] = None,
            Kind::InvalidFusion,
        ),
        (
            "nil swap entry",
            |g| g.swap_config.as_mut().unwrap().entries[0] = None,
            Kind::InvalidSwapEntry,
        ),
        (
            "nil token",
            |g| g.token_config.as_mut().unwrap().tokens[1] = None,
            Kind::InvalidToken,
        ),
        (
            "nil legacy entry",
            |g| g.pillar_config.as_mut().unwrap().legacy_entries[0] = None,
            Kind::InvalidLegacyPillar,
        ),
        (
            "nil pillar",
            |g| g.pillar_config.as_mut().unwrap().pillars[0] = None,
            Kind::InvalidPillar,
        ),
        (
            "nil delegation",
            |g| g.pillar_config.as_mut().unwrap().delegations = vec![None],
            Kind::InvalidDelegation,
        ),
        (
            "nil spork",
            |g| {
                g.spork_config = Some(SporkConfig {
                    sporks: Some(vec![None]),
                })
            },
            Kind::InvalidSpork,
        ),
    ]);
}

#[test]
fn test_devnet_genesis_fixture_passes() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("devnet_genesis.json");
    let store = read_genesis_config_from_file(&fixture).unwrap();
    assert_eq!(store.chain_identifier(), 69);
    assert_eq!(store.get_genesis_momentum().height, 1);
}

// ============================================================================
// Embedded Alphanet genesis
// ============================================================================

const EMBEDDED_GENESIS_HASH_HEX: &str =
    "9e204601d1b7b1427fe12bc82622e610d8a6ad43c40abf020eb66e538bb8eeb0";

#[test]
fn test_embedded_genesis_checksum() {
    let expected = Hash::from_hex_panic(EMBEDDED_GENESIS_HASH_HEX);
    let gen = make_embedded_genesis_config();
    assert_eq!(gen.get_genesis_momentum().hash, expected);
    assert!(gen.is_genesis_momentum(expected));
}

#[test]
fn test_embedded_genesis_passes_check_genesis() {
    check_genesis(Some(embedded_genesis())).unwrap();
}

// ============================================================================
// Mock genesis
// ============================================================================

const MOCK_GENESIS_HASH_HEX: &str =
    "0385d849ee33b94c8783288c148e3ae741c2ecec98b08b3f59d6bcc219168fe5";

#[test]
fn test_mock_genesis_checksum() {
    assert_eq!(
        new_genesis(mock::embedded_genesis())
            .get_genesis_momentum()
            .hash,
        Hash::from_hex_panic(MOCK_GENESIS_HASH_HEX)
    );
}

#[test]
fn test_mock_genesis_passes_check_genesis() {
    check_genesis(Some(mock::embedded_genesis())).unwrap();
}

// ============================================================================
// Fixtures and properties
// ============================================================================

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
fn test_devnet_sporks_seeded_in_chain_init() {
    use std::sync::Arc;
    use zenon_chain::Chain;
    use zenon_common::types::SPORK_CONTRACT;
    use zenon_store::{StoreConfig, VersionedStore};

    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("devnet_genesis.json");
    let gen = read_genesis_config_from_file(&fixture).unwrap();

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

#[test]
fn prop_check_genesis_fusion_amount_classification_and_json_roundtrip() {
    use zenon_testkit::{check_prop_with, PropConfig};

    check_prop_with(
        "genesis_fusion_amount_classification",
        PropConfig::default().cases(128),
        |gen| -> Result<(), String> {
            let mut g = valid_check_config();
            let rejected = |g: &GenesisConfig| match check_genesis(Some(g)) {
                Err(err) if err.kind() == GenesisErrorKind::InvalidFusionAmount => Ok(()),
                other => Err(format!("expected InvalidFusionAmount, got {other:?}")),
            };
            // The same config with the fusion amount written as `amount`.
            let with_amount_text = |amount: &str| {
                let json = serde_json::to_string(&valid_check_config()).unwrap();
                let valid = format!(r#""Amount":{}"#, FUSE_MIN_AMOUNT.to_dec_string());
                assert_eq!(json.matches(&valid).count(), 1);
                json.replace(&valid, &format!(r#""Amount":{amount}"#))
            };
            let refused_by_parser = |json: String| match decode_genesis_config_json(json.as_bytes())
            {
                Err(err) if err.kind() == GenesisErrorKind::InvalidGenesisJson => Ok(()),
                other => Err(format!("expected InvalidGenesisJson, got {other:?}")),
            };
            match gen.range_u64(0..=4) {
                0 => {
                    // Whole fusion units, at least the fuse minimum.
                    let units = gen.range_u64(10..=10_000);
                    set_fusion(&mut g, U256::from_u64(units * COST_PER_FUSION_UNIT));
                    check_genesis(Some(&g)).map_err(|e| format!("valid fusion rejected: {e}"))?;
                    let decoded = decode_genesis_config_json(&serde_json::to_vec(&g).unwrap())
                        .map_err(|e| format!("decode failed: {e}"))?;
                    if decoded != g {
                        return Err("JSON roundtrip mismatch".into());
                    }
                    Ok(())
                }
                1 => {
                    // Whole units below the fuse minimum.
                    let units = gen.range_u64(0..=9);
                    set_fusion(&mut g, U256::from_u64(units * COST_PER_FUSION_UNIT));
                    rejected(&g)
                }
                2 => {
                    // A fraction of a unit.
                    let units = gen.range_u64(10..=1_000);
                    let rest = gen.range_u64(1..=(COST_PER_FUSION_UNIT - 1));
                    set_fusion(&mut g, U256::from_u64(units * COST_PER_FUSION_UNIT + rest));
                    rejected(&g)
                }
                3 => {
                    let amount = gen.range_u64(1..=1_000_000);
                    refused_by_parser(with_amount_text(&format!("-{amount}")))
                }
                _ => {
                    // 78 digits or more, which includes everything from 2^256 on.
                    let digits = gen.range_u64(77..=160) as usize;
                    refused_by_parser(with_amount_text(&format!("1{}", "0".repeat(digits))))
                }
            }
        },
    );
}
