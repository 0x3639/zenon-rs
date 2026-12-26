//! Genesis configuration consistency checks.
//!
//! 1:1 port of Go `chain/genesis/shared_tests.go` onto `WireInt` / `U256` / `U512`
//! (zero `BigInt` allocations).

use std::collections::{BTreeMap, HashSet};

use zenon_abi::constants::{COST_PER_FUSION_UNIT, FUSE_MIN_AMOUNT, PILLAR_STAKE_AMOUNT};
use zenon_common::math::{WireInt, I512, U256, U512};
use zenon_common::params::ALPHANET_CHAIN_IDENTIFIER;
use zenon_common::types::{
    Address, Hash, ZenonTokenStandard, PILLAR_CONTRACT, PLASMA_CONTRACT, QSR_TOKEN_STANDARD,
    SWAP_CONTRACT, ZNN_TOKEN_STANDARD,
};

use crate::config::GenesisConfig;
use crate::errors::{GenesisError, GenesisErrorKind};
use crate::genesis::new_genesis;

/// Converts a [`WireInt`] into a signed [`I512`] if its magnitude fits in 512 bits.
fn wire_to_i512(w: &WireInt) -> Option<I512> {
    match w {
        WireInt::Inline { neg, mag } => {
            Some(I512::from_parts(*neg && !mag.is_zero(), mag.widen::<8>()))
        }
        WireInt::Oversized { neg, mag_be } => {
            let mag = U512::from_be_slice(mag_be)?;
            Some(I512::from_parts(*neg && !mag.is_zero(), mag))
        }
    }
}

/// Compares a [`WireInt`] against a signed [`I512`] sum without allocation.
fn wire_eq_i512(w: &WireInt, target: I512) -> bool {
    wire_to_i512(w) == Some(target)
}

/// Adds a signed [`WireInt`] into a running [`I512`] accumulator.
fn add_wire_to_i512(acc: &mut I512, val: &WireInt, subject: &str) -> Result<(), GenesisError> {
    let addend = wire_to_i512(val)
        .ok_or_else(|| GenesisError::AmountOverflow(format!("{val} for {subject}")))?;
    *acc = acc
        .checked_add(addend)
        .ok_or_else(|| GenesisError::AmountOverflow(format!("sum overflow for {subject}")))?;
    Ok(())
}

fn check_account_balance(
    g: &GenesisConfig,
    addr: Address,
    required: &BTreeMap<ZenonTokenStandard, I512>,
) -> Result<(), GenesisError> {
    let genesis_blocks = g
        .genesis_blocks
        .as_ref()
        .ok_or_else(|| GenesisError::CheckFailed("GenesisBlocks is nil".to_owned()))?;

    let mut found = false;
    for (i, block_opt) in genesis_blocks.blocks.iter().enumerate() {
        let block = block_opt
            .as_ref()
            .ok_or_else(|| GenesisError::NilEntry(format!("GenesisBlocks.Blocks[{i}]")))?;
        if block.address != addr {
            continue;
        }
        found = true;

        for (&zts, amount_opt) in &block.balance_list {
            let amount = amount_opt.as_ref().ok_or_else(|| {
                GenesisError::NilAmount(format!("balance of {zts} for {}", block.address))
            })?;
            match required.get(&zts) {
                None => {
                    return Err(GenesisError::CheckFailed(format!(
                        "invalid balance for {addr} Extra token {zts}"
                    )));
                }
                Some(&required_amount) => {
                    if !wire_eq_i512(amount, required_amount) {
                        return Err(GenesisError::CheckFailed(format!(
                            "invalid balance for {addr} Expected {required_amount} {zts} but got {amount}"
                        )));
                    }
                }
            }
        }

        for (&token, &required_amount) in required {
            if !block.balance_list.contains_key(&token) && !required_amount.is_zero() {
                return Err(GenesisError::CheckFailed(format!(
                    "invalid balance for {addr} Expected token {token} to be present"
                )));
            }
        }
    }

    if !found {
        for (&token, &amount) in required {
            if !amount.is_zero() {
                return Err(GenesisError::CheckFailed(format!(
                    "invalid balance for {addr} Expected token {token} to be present"
                )));
            }
        }
    }

    Ok(())
}

/// Runs all consistency checks on an untrusted genesis config and returns the first failure
/// (`genesis.CheckGenesis`).
pub fn check_genesis(g: Option<&GenesisConfig>) -> Result<(), GenesisError> {
    check_fields_exist(g)?;
    let g = g.expect("check_fields_exist ensures config is Some");
    // Per-entry checks run before aggregate checks so sums only ever see present, non-negative
    // amounts that fit in uint256.
    check_entry_amounts(g)?;
    check_unique_genesis_addresses(g)?;
    check_legacy_entries(g)?;
    check_pillar_stakes(g)?;
    check_plasma_info(g)?;
    check_swap_account(g)?;
    check_pillar_balance(g)?;
    check_token_total_supply(g)?;
    Ok(())
}

/// Verifies that every mandatory section of the config is present; only `spork_config` and
/// `extra_data` are optional (`genesis.CheckFieldsExist`).
pub fn check_fields_exist(g: Option<&GenesisConfig>) -> Result<(), GenesisError> {
    let Some(g) = g else {
        return Err(GenesisError::NilEntry("genesis config".to_owned()));
    };
    if g.genesis_blocks.is_none() {
        return Err(GenesisError::CheckFailed("GenesisBlocks is nil".to_owned()));
    }
    if g.token_config.is_none() {
        return Err(GenesisError::CheckFailed("TokenConfig is nil".to_owned()));
    }
    if g.pillar_config.is_none() {
        return Err(GenesisError::CheckFailed("PillarConfig is nil".to_owned()));
    }
    if g.spork_address.is_none() {
        return Err(GenesisError::CheckFailed("SporkAddress is nil".to_owned()));
    }
    if g.plasma_config.is_none() {
        return Err(GenesisError::CheckFailed("PlasmaConfig is nil".to_owned()));
    }
    if g.swap_config.is_none() {
        return Err(GenesisError::CheckFailed("SwapConfig is nil".to_owned()));
    }
    Ok(())
}

/// Rejects a `None`, negative, or wider-than-uint256 amount, reporting a negative one with
/// `negative_kind`.
fn check_amount(
    amount: Option<&WireInt>,
    negative_kind: GenesisErrorKind,
    subject: String,
) -> Result<U256, GenesisError> {
    let Some(amount) = amount else {
        return Err(GenesisError::NilAmount(subject));
    };
    if amount.is_negative() {
        return Err(GenesisError::wrap_negative(
            negative_kind,
            format!("{amount} for {subject}"),
        ));
    }
    let Some(u) = amount.as_u256() else {
        return Err(GenesisError::AmountOverflow(format!(
            "{amount} for {subject}"
        )));
    };
    Ok(u)
}

/// Verifies that no list in the config holds a nil entry and that every per-entry amount is
/// present, non-negative, and fits in a uint256, and that fusions satisfy `FuseMinAmount` and
/// `CostPerFusionUnit` divisibility (`genesis.CheckEntryAmounts`).
pub fn check_entry_amounts(g: &GenesisConfig) -> Result<(), GenesisError> {
    let genesis_blocks = g
        .genesis_blocks
        .as_ref()
        .ok_or_else(|| GenesisError::CheckFailed("GenesisBlocks is nil".to_owned()))?;
    for (i, block_opt) in genesis_blocks.blocks.iter().enumerate() {
        let Some(block) = block_opt else {
            return Err(GenesisError::NilEntry(format!("GenesisBlocks.Blocks[{i}]")));
        };
        for (&zts, amount) in &block.balance_list {
            check_amount(
                amount.as_ref(),
                GenesisErrorKind::NegativeBalance,
                format!("balance of {zts} for {}", block.address),
            )?;
        }
    }

    let plasma_config = g
        .plasma_config
        .as_ref()
        .ok_or_else(|| GenesisError::CheckFailed("PlasmaConfig is nil".to_owned()))?;
    let cost_per_fusion_unit = U256::from_u64(COST_PER_FUSION_UNIT);
    for (i, fusion_opt) in plasma_config.fusions.iter().enumerate() {
        let Some(fusion) = fusion_opt else {
            return Err(GenesisError::NilEntry(format!("PlasmaConfig.Fusions[{i}]")));
        };
        let amount = check_amount(
            fusion.amount.as_ref(),
            GenesisErrorKind::NegativeFusion,
            format!("fusion {}", fusion.id),
        )?;
        let (_, rem) = amount.div_rem(cost_per_fusion_unit);
        if amount < FUSE_MIN_AMOUNT || !rem.is_zero() {
            return Err(GenesisError::InvalidFusionAmount(format!(
                "{amount} for fusion {}",
                fusion.id
            )));
        }
    }

    let swap_config = g
        .swap_config
        .as_ref()
        .ok_or_else(|| GenesisError::CheckFailed("SwapConfig is nil".to_owned()))?;
    for (i, entry_opt) in swap_config.entries.iter().enumerate() {
        let Some(entry) = entry_opt else {
            return Err(GenesisError::NilEntry(format!("SwapConfig.Entries[{i}]")));
        };
        check_amount(
            entry.znn.as_ref(),
            GenesisErrorKind::NegativeSwapAmount,
            format!("znn of swap entry {}", entry.key_id_hash),
        )?;
        check_amount(
            entry.qsr.as_ref(),
            GenesisErrorKind::NegativeSwapAmount,
            format!("qsr of swap entry {}", entry.key_id_hash),
        )?;
    }

    let token_config = g
        .token_config
        .as_ref()
        .ok_or_else(|| GenesisError::CheckFailed("TokenConfig is nil".to_owned()))?;
    for (i, token_opt) in token_config.tokens.iter().enumerate() {
        let Some(token) = token_opt else {
            return Err(GenesisError::NilEntry(format!("TokenConfig.Tokens[{i}]")));
        };
        check_amount(
            token.total_supply.as_ref(),
            GenesisErrorKind::NegativeSupply,
            format!("TotalSupply of {}", token.token_standard),
        )?;
        check_amount(
            token.max_supply.as_ref(),
            GenesisErrorKind::NegativeSupply,
            format!("MaxSupply of {}", token.token_standard),
        )?;
    }

    let pillar_config = g
        .pillar_config
        .as_ref()
        .ok_or_else(|| GenesisError::CheckFailed("PillarConfig is nil".to_owned()))?;
    for (i, delegation_opt) in pillar_config.delegations.iter().enumerate() {
        if delegation_opt.is_none() {
            return Err(GenesisError::NilEntry(format!(
                "PillarConfig.Delegations[{i}]"
            )));
        }
    }

    if let Some(spork_config) = &g.spork_config {
        for (i, spork_opt) in spork_config.sporks.iter().enumerate() {
            if spork_opt.is_none() {
                return Err(GenesisError::NilEntry(format!("SporkConfig.Sporks[{i}]")));
            }
        }
    }

    Ok(())
}

/// Verifies that no address is given the same token by two `GenesisBlocks` entries
/// (`genesis.CheckUniqueGenesisAddresses`).
pub fn check_unique_genesis_addresses(g: &GenesisConfig) -> Result<(), GenesisError> {
    let genesis_blocks = g
        .genesis_blocks
        .as_ref()
        .ok_or_else(|| GenesisError::CheckFailed("GenesisBlocks is nil".to_owned()))?;
    let mut seen: HashSet<(Address, ZenonTokenStandard)> =
        HashSet::with_capacity(genesis_blocks.blocks.len());
    for (i, block_opt) in genesis_blocks.blocks.iter().enumerate() {
        let Some(block) = block_opt else {
            return Err(GenesisError::NilEntry(format!("GenesisBlocks.Blocks[{i}]")));
        };
        for &zts in block.balance_list.keys() {
            let key = (block.address, zts);
            if !seen.insert(key) {
                return Err(GenesisError::DuplicateAddress(format!(
                    "{} given {zts} more than once",
                    block.address
                )));
            }
        }
    }
    Ok(())
}

/// Verifies that every legacy pillar entry has at least one slot (`genesis.CheckLegacyEntries`).
pub fn check_legacy_entries(g: &GenesisConfig) -> Result<(), GenesisError> {
    let pillar_config = g
        .pillar_config
        .as_ref()
        .ok_or_else(|| GenesisError::CheckFailed("PillarConfig is nil".to_owned()))?;
    for (i, entry_opt) in pillar_config.legacy_entries.iter().enumerate() {
        let Some(entry) = entry_opt else {
            return Err(GenesisError::NilEntry(format!(
                "PillarConfig.LegacyEntries[{i}]"
            )));
        };
        if entry.pillar_count == 0 {
            return Err(GenesisError::ZeroLegacySlots(format!(
                "legacy entry {}",
                entry.key_id_hash
            )));
        }
    }
    Ok(())
}

/// Verifies that every genesis pillar stakes exactly `PILLAR_STAKE_AMOUNT`
/// (`genesis.CheckPillarStakes`).
pub fn check_pillar_stakes(g: &GenesisConfig) -> Result<(), GenesisError> {
    let pillar_config = g
        .pillar_config
        .as_ref()
        .ok_or_else(|| GenesisError::CheckFailed("PillarConfig is nil".to_owned()))?;
    let expected = WireInt::from_u256(PILLAR_STAKE_AMOUNT);
    for (i, pillar_opt) in pillar_config.pillars.iter().enumerate() {
        let Some(pillar) = pillar_opt else {
            return Err(GenesisError::NilEntry(format!("PillarConfig.Pillars[{i}]")));
        };
        if pillar.amount.as_ref() != Some(&expected) {
            let amount_str = pillar
                .amount
                .as_ref()
                .map_or_else(|| "<nil>".to_owned(), ToString::to_string);
            return Err(GenesisError::PillarStakeAmount(format!(
                "pillar {:?} stakes {amount_str}, expected {PILLAR_STAKE_AMOUNT}",
                pillar.name.as_str()
            )));
        }
    }
    Ok(())
}

/// Refuses `PlasmaConfig.Variables` on Alphanet, whose genesis predates the field, and any value
/// outside the `SetVariables` limits on other chains.
pub(crate) fn check_plasma_variables(g: &GenesisConfig) -> Result<(), GenesisError> {
    let Some(variables) = g.plasma_config.as_ref().and_then(|c| c.variables) else {
        return Ok(());
    };
    if g.chain_identifier == ALPHANET_CHAIN_IDENTIFIER {
        return Err(GenesisError::InvalidPlasmaVariables(format!(
            "PlasmaConfig.Variables is forbidden on Alphanet (chainIdentifier={})",
            g.chain_identifier
        )));
    }
    if !variables.within_limits() {
        return Err(GenesisError::InvalidPlasmaVariables(
            "forbidden parameter".to_owned(),
        ));
    }
    Ok(())
}

/// Verifies that no fusion entry is nil and that the plasma contract's QSR balance equals the
/// total fused amount (`genesis.CheckPlasmaInfo`).
pub fn check_plasma_info(g: &GenesisConfig) -> Result<(), GenesisError> {
    let plasma_config = g
        .plasma_config
        .as_ref()
        .ok_or_else(|| GenesisError::CheckFailed("PlasmaConfig is nil".to_owned()))?;
    let mut total_amount = I512::ZERO;

    for (idx, fusion_opt) in plasma_config.fusions.iter().enumerate() {
        let Some(fusion) = fusion_opt else {
            return Err(GenesisError::CheckFailed(format!(
                "nil FusionInfo for {idx}"
            )));
        };
        let amount = fusion
            .amount
            .as_ref()
            .ok_or_else(|| GenesisError::NilAmount(format!("fusion {}", fusion.id)))?;
        add_wire_to_i512(&mut total_amount, amount, &format!("fusion {}", fusion.id))?;
    }

    check_plasma_variables(g)?;

    let mut required = BTreeMap::new();
    required.insert(QSR_TOKEN_STANDARD, total_amount);
    check_account_balance(g, PLASMA_CONTRACT, &required)
}

/// Verifies that every swap entry declares both ZNN and QSR amounts and that the swap contract
/// holds no genesis balance (`genesis.CheckSwapAccount`).
pub fn check_swap_account(g: &GenesisConfig) -> Result<(), GenesisError> {
    let swap_config = g
        .swap_config
        .as_ref()
        .ok_or_else(|| GenesisError::CheckFailed("SwapConfig is nil".to_owned()))?;

    for (i, entry_opt) in swap_config.entries.iter().enumerate() {
        let Some(entry) = entry_opt else {
            return Err(GenesisError::NilEntry(format!("SwapConfig.Entries[{i}]")));
        };
        if entry.qsr.is_none() || entry.znn.is_none() {
            return Err(GenesisError::CheckFailed(format!(
                "invalid swap balance for KeyIdHash {}",
                entry.key_id_hash
            )));
        }
    }

    let mut given = BTreeMap::new();
    given.insert(ZNN_TOKEN_STANDARD, I512::ZERO);
    given.insert(QSR_TOKEN_STANDARD, I512::ZERO);
    check_account_balance(g, SWAP_CONTRACT, &given)
}

/// Verifies that the pillar contract's ZNN balance equals the sum of all pillars' staked amounts
/// (`genesis.CheckPillarBalance`).
pub fn check_pillar_balance(g: &GenesisConfig) -> Result<(), GenesisError> {
    let pillar_config = g
        .pillar_config
        .as_ref()
        .ok_or_else(|| GenesisError::CheckFailed("PillarConfig is nil".to_owned()))?;
    let mut total_amount = I512::ZERO;

    for (i, pillar_opt) in pillar_config.pillars.iter().enumerate() {
        let Some(pillar) = pillar_opt else {
            return Err(GenesisError::NilEntry(format!("PillarConfig.Pillars[{i}]")));
        };
        let amount = pillar
            .amount
            .as_ref()
            .ok_or_else(|| GenesisError::NilAmount(format!("pillar {:?}", pillar.name)))?;
        add_wire_to_i512(
            &mut total_amount,
            amount,
            &format!("pillar {:?}", pillar.name),
        )?;
    }

    let mut required = BTreeMap::new();
    required.insert(ZNN_TOKEN_STANDARD, total_amount);
    check_account_balance(g, PILLAR_CONTRACT, &required)
}

/// Verifies that every declared token's `TotalSupply` equals the sum distributed via
/// `GenesisBlocks`, and no balance uses an undeclared ZTS (`genesis.CheckTokenTotalSupply`).
pub fn check_token_total_supply(g: &GenesisConfig) -> Result<(), GenesisError> {
    let genesis_blocks = g
        .genesis_blocks
        .as_ref()
        .ok_or_else(|| GenesisError::CheckFailed("GenesisBlocks is nil".to_owned()))?;
    let token_config = g
        .token_config
        .as_ref()
        .ok_or_else(|| GenesisError::CheckFailed("TokenConfig is nil".to_owned()))?;

    let mut given: BTreeMap<ZenonTokenStandard, I512> = BTreeMap::new();
    for (i, block_opt) in genesis_blocks.blocks.iter().enumerate() {
        let Some(block) = block_opt else {
            return Err(GenesisError::NilEntry(format!("GenesisBlocks.Blocks[{i}]")));
        };
        for (&zts, amount_opt) in &block.balance_list {
            let amount = amount_opt.as_ref().ok_or_else(|| {
                GenesisError::NilAmount(format!("balance of {zts} for {}", block.address))
            })?;
            let entry = given.entry(zts).or_insert(I512::ZERO);
            add_wire_to_i512(
                entry,
                amount,
                &format!("balance of {zts} for {}", block.address),
            )?;
        }
    }

    for (i, token_opt) in token_config.tokens.iter().enumerate() {
        let Some(token) = token_opt else {
            return Err(GenesisError::NilEntry(format!("TokenConfig.Tokens[{i}]")));
        };
        let Some(&total) = given.get(&token.token_standard) else {
            return Err(GenesisError::CheckFailed(format!(
                "token {:?} declared but not given at all",
                token
            )));
        };
        let matches = token
            .total_supply
            .as_ref()
            .is_some_and(|ts| wire_eq_i512(ts, total));
        if !matches {
            return Err(GenesisError::CheckFailed(format!(
                "invalid token total balance for {:?} Expected {total} but got {:?}",
                token, token.total_supply
            )));
        }
    }

    for &zts in given.keys() {
        let found = token_config
            .tokens
            .iter()
            .filter_map(|t| t.as_ref())
            .any(|token| token.token_standard == zts);
        if !found {
            return Err(GenesisError::CheckFailed(format!(
                "invalid token {zts} given but not declared"
            )));
        }
    }

    Ok(())
}

/// Ensures that building the genesis momentum from `g` yields `expected`
/// (`genesis.CheckGenesisCheckSum`).
pub fn check_genesis_check_sum(g: &GenesisConfig, expected: Hash) -> Result<(), GenesisError> {
    let genesis = new_genesis(g);
    let check_sum = genesis.get_genesis_momentum().hash;
    if check_sum != expected {
        return Err(GenesisError::CheckFailed(format!(
            "invalid genesis-momentum hash. Expected {expected} but got {check_sum}"
        )));
    }
    Ok(())
}
