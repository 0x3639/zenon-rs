//! Go `encoding/json` (`json.NewDecoder.Decode`) compatible decoder for [`GenesisConfig`],
//! built directly on `zenon_common::go_json` (zero duplicated scanner/cursor code).
//!
//! Preserves exact `IncompleteGenesisJson` (EOF / truncated value up to depth 10,000) vs
//! `InvalidGenesisJson` (malformed syntax, depth > 10,000, or type errors) error taxonomy,
//! Unicode simple case-folding, Go slice backing-array merge semantics (`GoSliceBuf`), and
//! arbitrary-precision `Option<WireInt>` parsing so `check_genesis` can report exact sentinel
//! errors for negative or `> 2^256 - 1` amounts.

use std::collections::BTreeMap;

use zenon_abi::abi::GoString;
use zenon_abi::definition::{DelegationInfo, LegacyPillarEntry, PlasmaVariables, Spork};
use zenon_common::go_json::{
    go_json_key_eq, scan_one_json_value, GoJsonError, GoSliceBuf, JsonCursor,
};
use zenon_common::math::WireInt;
use zenon_common::types::{Address, Hash, ZenonTokenStandard};

use crate::config::{
    GenesisBlockConfig, GenesisBlocksConfig, GenesisConfig, GenesisFusionInfo, GenesisPillarInfo,
    GenesisSwapAssets, GenesisTokenInfo, PillarContractConfig, PlasmaContractConfig, SporkConfig,
    SwapContractConfig, TokenContractConfig,
};
use crate::errors::GenesisError;

#[inline]
fn map_scan_err(err: GoJsonError) -> GenesisError {
    match err {
        GoJsonError::Eof | GoJsonError::UnexpectedEof(_) => GenesisError::IncompleteGenesisJson,
        GoJsonError::Syntax(_)
        | GoJsonError::DepthExceeded
        | GoJsonError::TypeMismatch(_)
        | GoJsonError::NumberOutOfRange(_) => GenesisError::InvalidGenesisJson,
    }
}

#[inline]
fn map_decode_err(_err: GoJsonError) -> GenesisError {
    GenesisError::InvalidGenesisJson
}

/// Decodes a [`GenesisConfig`] from raw JSON bytes with 1:1 Go `json.NewDecoder.Decode` parity.
pub(crate) fn decode_genesis_config_json(bytes: &[u8]) -> Result<GenesisConfig, GenesisError> {
    let value_slice = scan_one_json_value(bytes).map_err(map_scan_err)?;
    let mut cursor = JsonCursor::new(value_slice);
    let mut buf = GenesisConfigBuf::default();
    decode_root_genesis_config(&mut cursor, &mut buf).map_err(map_decode_err)?;
    Ok(buf.into_config())
}

// ============================================================================
// Go slice backing-array decode buffers
// ============================================================================

#[derive(Default)]
struct GenesisConfigBuf {
    chain_identifier: u64,
    extra_data: String,
    genesis_timestamp_sec: i64,
    spork_address: Option<Address>,
    pillar_config: Option<PillarContractConfigBuf>,
    token_config: Option<TokenContractConfigBuf>,
    plasma_config: Option<PlasmaContractConfigBuf>,
    swap_config: Option<SwapContractConfigBuf>,
    spork_config: Option<SporkConfigBuf>,
    genesis_blocks: Option<GenesisBlocksConfigBuf>,
}

impl GenesisConfigBuf {
    fn into_config(self) -> GenesisConfig {
        GenesisConfig {
            chain_identifier: self.chain_identifier,
            extra_data: self.extra_data,
            genesis_timestamp_sec: self.genesis_timestamp_sec,
            spork_address: self.spork_address,
            pillar_config: self.pillar_config.map(|c| PillarContractConfig {
                pillars: c.pillars.into_vec(),
                delegations: c.delegations.into_vec(),
                legacy_entries: c.legacy_entries.into_vec(),
            }),
            token_config: self.token_config.map(|c| TokenContractConfig {
                tokens: c.tokens.into_vec(),
            }),
            plasma_config: self.plasma_config.map(|c| PlasmaContractConfig {
                fusions: c.fusions.into_vec(),
                variables: c.variables,
            }),
            swap_config: self.swap_config.map(|c| SwapContractConfig {
                entries: c.entries.into_vec(),
            }),
            spork_config: self.spork_config.map(|c| SporkConfig {
                sporks: c.sporks.into_vec(),
            }),
            genesis_blocks: self.genesis_blocks.map(|c| GenesisBlocksConfig {
                blocks: c.blocks.into_vec(),
            }),
        }
    }
}

#[derive(Default)]
struct PillarContractConfigBuf {
    pillars: GoSliceBuf<GenesisPillarInfo>,
    delegations: GoSliceBuf<DelegationInfo>,
    legacy_entries: GoSliceBuf<LegacyPillarEntry>,
}

#[derive(Default)]
struct TokenContractConfigBuf {
    tokens: GoSliceBuf<GenesisTokenInfo>,
}

#[derive(Default)]
struct PlasmaContractConfigBuf {
    fusions: GoSliceBuf<GenesisFusionInfo>,
    variables: Option<PlasmaVariables>,
}

#[derive(Default)]
struct SwapContractConfigBuf {
    entries: GoSliceBuf<GenesisSwapAssets>,
}

#[derive(Default)]
struct SporkConfigBuf {
    sporks: GoSliceBuf<Spork>,
}

#[derive(Default)]
struct GenesisBlocksConfigBuf {
    blocks: GoSliceBuf<GenesisBlockConfig>,
}

// ============================================================================
// Primitive & container field decoders over `JsonCursor`
// ============================================================================

fn decode_u64(c: &mut JsonCursor<'_>, dst: &mut u64) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.try_consume_null()? {
        return Ok(());
    }
    *dst = c.parse_u64()?;
    Ok(())
}

fn decode_u8(c: &mut JsonCursor<'_>, dst: &mut u8) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.try_consume_null()? {
        return Ok(());
    }
    *dst = c.parse_u8()?;
    Ok(())
}

fn decode_i64(c: &mut JsonCursor<'_>, dst: &mut i64) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.try_consume_null()? {
        return Ok(());
    }
    *dst = c.parse_i64()?;
    Ok(())
}

fn decode_bool(c: &mut JsonCursor<'_>, dst: &mut bool) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.try_consume_null()? {
        return Ok(());
    }
    *dst = c.parse_bool()?;
    Ok(())
}

fn decode_string(c: &mut JsonCursor<'_>, dst: &mut String) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.try_consume_null()? {
        return Ok(());
    }
    *dst = c.parse_string()?;
    Ok(())
}

fn decode_go_string(c: &mut JsonCursor<'_>, dst: &mut GoString) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.try_consume_null()? {
        return Ok(());
    }
    *dst = GoString::from(c.parse_string()?);
    Ok(())
}

fn decode_address(c: &mut JsonCursor<'_>, dst: &mut Address) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.try_consume_null()? {
        return Ok(());
    }
    let s = c.parse_string()?;
    *dst = Address::parse(&s).map_err(|e| GoJsonError::TypeMismatch(e.to_string()))?;
    Ok(())
}

fn decode_opt_address(
    c: &mut JsonCursor<'_>,
    dst: &mut Option<Address>,
) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.try_consume_null()? {
        *dst = None;
        return Ok(());
    }
    let s = c.parse_string()?;
    *dst = Some(Address::parse(&s).map_err(|e| GoJsonError::TypeMismatch(e.to_string()))?);
    Ok(())
}

fn decode_hash(c: &mut JsonCursor<'_>, dst: &mut Hash) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.try_consume_null()? {
        return Ok(());
    }
    let s = c.parse_string()?;
    *dst = Hash::from_hex(&s).map_err(|e| GoJsonError::TypeMismatch(e.to_string()))?;
    Ok(())
}

fn decode_zts(c: &mut JsonCursor<'_>, dst: &mut ZenonTokenStandard) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.try_consume_null()? {
        return Ok(());
    }
    let s = c.parse_string()?;
    *dst = ZenonTokenStandard::parse(&s).map_err(|e| GoJsonError::TypeMismatch(e.to_string()))?;
    Ok(())
}

fn decode_opt_wire_int(
    c: &mut JsonCursor<'_>,
    dst: &mut Option<WireInt>,
) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.try_consume_null()? {
        *dst = None;
        return Ok(());
    }
    // Pass `None` for max_len so arbitrarily wide integers decode into `WireInt::Oversized` and
    // are reported as `GenesisError::AmountOverflow` by `check_genesis` (exact Go parity).
    let parsed = c.parse_wire_int_strict(None)?;
    *dst = Some(parsed);
    Ok(())
}

fn decode_object(
    c: &mut JsonCursor<'_>,
    mut on_field: impl FnMut(&mut JsonCursor<'_>, &str) -> Result<(), GoJsonError>,
) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.peek() != Some(b'{') {
        return Err(GoJsonError::TypeMismatch("expected JSON object".into()));
    }
    let _ = c.for_each_object_field(|key, cursor| on_field(cursor, key))?;
    Ok(())
}

fn decode_opt_struct_with<T>(
    c: &mut JsonCursor<'_>,
    dst: &mut Option<T>,
    make_default: fn() -> T,
    decode_fields: fn(&mut JsonCursor<'_>, &mut T) -> Result<(), GoJsonError>,
) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.try_consume_null()? {
        *dst = None;
        return Ok(());
    }
    if c.peek() != Some(b'{') {
        return Err(GoJsonError::TypeMismatch("expected JSON object".into()));
    }
    let inner = dst.get_or_insert_with(make_default);
    decode_fields(c, inner)
}

fn decode_opt_struct<T: Default>(
    c: &mut JsonCursor<'_>,
    dst: &mut Option<T>,
    decode_fields: fn(&mut JsonCursor<'_>, &mut T) -> Result<(), GoJsonError>,
) -> Result<(), GoJsonError> {
    decode_opt_struct_with(c, dst, T::default, decode_fields)
}

fn decode_ptr_slice_with<T>(
    c: &mut JsonCursor<'_>,
    dst: &mut GoSliceBuf<T>,
    make_default: fn() -> T,
    decode_elem: fn(&mut JsonCursor<'_>, &mut T) -> Result<(), GoJsonError>,
) -> Result<(), GoJsonError> {
    dst.merge_array(c, |cur, slot| {
        decode_opt_struct_with(cur, slot, make_default, decode_elem)
    })
}

fn decode_ptr_slice<T: Default>(
    c: &mut JsonCursor<'_>,
    dst: &mut GoSliceBuf<T>,
    decode_elem: fn(&mut JsonCursor<'_>, &mut T) -> Result<(), GoJsonError>,
) -> Result<(), GoJsonError> {
    decode_ptr_slice_with(c, dst, T::default, decode_elem)
}

fn decode_balance_list(
    c: &mut JsonCursor<'_>,
    dst: &mut BTreeMap<ZenonTokenStandard, Option<WireInt>>,
) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.try_consume_null()? {
        dst.clear();
        return Ok(());
    }
    decode_object(c, |cur, key| {
        let mut val: Option<WireInt> = None;
        decode_opt_wire_int(cur, &mut val)?;
        let zts =
            ZenonTokenStandard::parse(key).map_err(|e| GoJsonError::TypeMismatch(e.to_string()))?;
        dst.insert(zts, val);
        Ok(())
    })
}

// ============================================================================
// GenesisConfig schema decoders
// ============================================================================

fn decode_root_genesis_config(
    c: &mut JsonCursor<'_>,
    dst: &mut GenesisConfigBuf,
) -> Result<(), GoJsonError> {
    c.skip_ws();
    if c.try_consume_null()? {
        return Ok(());
    }
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "ChainIdentifier") {
            decode_u64(cur, &mut dst.chain_identifier)
        } else if go_json_key_eq(key, "ExtraData") {
            decode_string(cur, &mut dst.extra_data)
        } else if go_json_key_eq(key, "GenesisTimestampSec") {
            decode_i64(cur, &mut dst.genesis_timestamp_sec)
        } else if go_json_key_eq(key, "SporkAddress") {
            decode_opt_address(cur, &mut dst.spork_address)
        } else if go_json_key_eq(key, "PillarConfig") {
            decode_opt_struct(cur, &mut dst.pillar_config, decode_pillar_contract_config)
        } else if go_json_key_eq(key, "TokenConfig") {
            decode_opt_struct(cur, &mut dst.token_config, decode_token_contract_config)
        } else if go_json_key_eq(key, "PlasmaConfig") {
            decode_opt_struct(cur, &mut dst.plasma_config, decode_plasma_contract_config)
        } else if go_json_key_eq(key, "SwapConfig") {
            decode_opt_struct(cur, &mut dst.swap_config, decode_swap_contract_config)
        } else if go_json_key_eq(key, "SporkConfig") {
            decode_opt_struct(cur, &mut dst.spork_config, decode_spork_config)
        } else if go_json_key_eq(key, "GenesisBlocks") {
            decode_opt_struct(cur, &mut dst.genesis_blocks, decode_genesis_blocks_config)
        } else {
            cur.skip_value()
        }
    })
}

fn decode_pillar_contract_config(
    c: &mut JsonCursor<'_>,
    dst: &mut PillarContractConfigBuf,
) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "Pillars") {
            decode_ptr_slice(cur, &mut dst.pillars, decode_pillar_info)
        } else if go_json_key_eq(key, "Delegations") {
            decode_ptr_slice_with(
                cur,
                &mut dst.delegations,
                || DelegationInfo {
                    backer: Address::ZERO,
                    name: GoString::default(),
                },
                decode_delegation_info,
            )
        } else if go_json_key_eq(key, "LegacyEntries") {
            decode_ptr_slice_with(
                cur,
                &mut dst.legacy_entries,
                || LegacyPillarEntry {
                    pillar_count: 0,
                    key_id_hash: Hash::ZERO,
                },
                decode_legacy_pillar_entry,
            )
        } else {
            cur.skip_value()
        }
    })
}

fn decode_pillar_info(
    c: &mut JsonCursor<'_>,
    dst: &mut GenesisPillarInfo,
) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "Name") {
            decode_go_string(cur, &mut dst.name)
        } else if go_json_key_eq(key, "BlockProducingAddress") {
            decode_address(cur, &mut dst.block_producing_address)
        } else if go_json_key_eq(key, "RewardWithdrawAddress") {
            decode_address(cur, &mut dst.reward_withdraw_address)
        } else if go_json_key_eq(key, "StakeAddress") {
            decode_address(cur, &mut dst.stake_address)
        } else if go_json_key_eq(key, "Amount") {
            decode_opt_wire_int(cur, &mut dst.amount)
        } else if go_json_key_eq(key, "RegistrationTime") {
            decode_i64(cur, &mut dst.registration_time)
        } else if go_json_key_eq(key, "RevokeTime") {
            decode_i64(cur, &mut dst.revoke_time)
        } else if go_json_key_eq(key, "GiveBlockRewardPercentage") {
            decode_u8(cur, &mut dst.give_block_reward_percentage)
        } else if go_json_key_eq(key, "GiveDelegateRewardPercentage") {
            decode_u8(cur, &mut dst.give_delegate_reward_percentage)
        } else if go_json_key_eq(key, "PillarType") {
            decode_u8(cur, &mut dst.pillar_type)
        } else {
            cur.skip_value()
        }
    })
}

fn decode_delegation_info(
    c: &mut JsonCursor<'_>,
    dst: &mut DelegationInfo,
) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "Backer") {
            decode_address(cur, &mut dst.backer)
        } else if go_json_key_eq(key, "Name") {
            decode_go_string(cur, &mut dst.name)
        } else {
            cur.skip_value()
        }
    })
}

fn decode_legacy_pillar_entry(
    c: &mut JsonCursor<'_>,
    dst: &mut LegacyPillarEntry,
) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "pillarCount") {
            decode_u8(cur, &mut dst.pillar_count)
        } else if go_json_key_eq(key, "keyIdHash") {
            decode_hash(cur, &mut dst.key_id_hash)
        } else {
            cur.skip_value()
        }
    })
}

fn decode_token_contract_config(
    c: &mut JsonCursor<'_>,
    dst: &mut TokenContractConfigBuf,
) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "Tokens") {
            decode_ptr_slice(cur, &mut dst.tokens, decode_token_info)
        } else {
            cur.skip_value()
        }
    })
}

fn decode_token_info(
    c: &mut JsonCursor<'_>,
    dst: &mut GenesisTokenInfo,
) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "owner") {
            decode_address(cur, &mut dst.owner)
        } else if go_json_key_eq(key, "tokenName") {
            decode_go_string(cur, &mut dst.token_name)
        } else if go_json_key_eq(key, "tokenSymbol") {
            decode_go_string(cur, &mut dst.token_symbol)
        } else if go_json_key_eq(key, "tokenDomain") {
            decode_go_string(cur, &mut dst.token_domain)
        } else if go_json_key_eq(key, "totalSupply") {
            decode_opt_wire_int(cur, &mut dst.total_supply)
        } else if go_json_key_eq(key, "maxSupply") {
            decode_opt_wire_int(cur, &mut dst.max_supply)
        } else if go_json_key_eq(key, "decimals") {
            decode_u8(cur, &mut dst.decimals)
        } else if go_json_key_eq(key, "isMintable") {
            decode_bool(cur, &mut dst.is_mintable)
        } else if go_json_key_eq(key, "isBurnable") {
            decode_bool(cur, &mut dst.is_burnable)
        } else if go_json_key_eq(key, "isUtility") {
            decode_bool(cur, &mut dst.is_utility)
        } else if go_json_key_eq(key, "tokenStandard") {
            decode_zts(cur, &mut dst.token_standard)
        } else {
            cur.skip_value()
        }
    })
}

fn decode_plasma_contract_config(
    c: &mut JsonCursor<'_>,
    dst: &mut PlasmaContractConfigBuf,
) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "Fusions") {
            decode_ptr_slice(cur, &mut dst.fusions, decode_fusion_info)
        } else if go_json_key_eq(key, "Variables") {
            decode_opt_struct_with(
                cur,
                &mut dst.variables,
                // Omitted keys are Go zero values, not the protocol defaults, and fail the check.
                || PlasmaVariables {
                    max_base_plasma_in_momentum: 0,
                    fused_plasma_target: 0,
                    pow_plasma_target: 0,
                    max_price_change_percent: 0,
                    price_change_denominator: 0,
                },
                decode_plasma_variables,
            )
        } else {
            cur.skip_value()
        }
    })
}

fn decode_plasma_variables(
    c: &mut JsonCursor<'_>,
    dst: &mut PlasmaVariables,
) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "MaxBasePlasmaInMomentum") {
            decode_u64(cur, &mut dst.max_base_plasma_in_momentum)
        } else if go_json_key_eq(key, "FusedPlasmaTarget") {
            decode_u64(cur, &mut dst.fused_plasma_target)
        } else if go_json_key_eq(key, "PowPlasmaTarget") {
            decode_u64(cur, &mut dst.pow_plasma_target)
        } else if go_json_key_eq(key, "MaxPriceChangePercent") {
            decode_u8(cur, &mut dst.max_price_change_percent)
        } else if go_json_key_eq(key, "PriceChangeDenominator") {
            decode_u8(cur, &mut dst.price_change_denominator)
        } else {
            cur.skip_value()
        }
    })
}

fn decode_fusion_info(
    c: &mut JsonCursor<'_>,
    dst: &mut GenesisFusionInfo,
) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "owner") {
            decode_address(cur, &mut dst.owner)
        } else if go_json_key_eq(key, "id") {
            decode_hash(cur, &mut dst.id)
        } else if go_json_key_eq(key, "amount") {
            decode_opt_wire_int(cur, &mut dst.amount)
        } else if go_json_key_eq(key, "withdrawHeight") {
            decode_u64(cur, &mut dst.expiration_height)
        } else if go_json_key_eq(key, "beneficiaryAddress") {
            decode_address(cur, &mut dst.beneficiary)
        } else {
            cur.skip_value()
        }
    })
}

fn decode_swap_contract_config(
    c: &mut JsonCursor<'_>,
    dst: &mut SwapContractConfigBuf,
) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "Entries") {
            decode_ptr_slice(cur, &mut dst.entries, decode_swap_assets)
        } else {
            cur.skip_value()
        }
    })
}

fn decode_swap_assets(
    c: &mut JsonCursor<'_>,
    dst: &mut GenesisSwapAssets,
) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "keyIdHash") {
            decode_hash(cur, &mut dst.key_id_hash)
        } else if go_json_key_eq(key, "znn") {
            decode_opt_wire_int(cur, &mut dst.znn)
        } else if go_json_key_eq(key, "qsr") {
            decode_opt_wire_int(cur, &mut dst.qsr)
        } else {
            cur.skip_value()
        }
    })
}

fn decode_spork_config(
    c: &mut JsonCursor<'_>,
    dst: &mut SporkConfigBuf,
) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "Sporks") {
            decode_ptr_slice_with(
                cur,
                &mut dst.sporks,
                || Spork {
                    id: Hash::ZERO,
                    name: GoString::default(),
                    description: GoString::default(),
                    activated: false,
                    enforcement_height: 0,
                },
                decode_spork,
            )
        } else {
            cur.skip_value()
        }
    })
}

fn decode_spork(c: &mut JsonCursor<'_>, dst: &mut Spork) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "id") {
            decode_hash(cur, &mut dst.id)
        } else if go_json_key_eq(key, "name") {
            decode_go_string(cur, &mut dst.name)
        } else if go_json_key_eq(key, "description") {
            decode_go_string(cur, &mut dst.description)
        } else if go_json_key_eq(key, "activated") {
            decode_bool(cur, &mut dst.activated)
        } else if go_json_key_eq(key, "enforcementHeight") {
            decode_u64(cur, &mut dst.enforcement_height)
        } else {
            cur.skip_value()
        }
    })
}

fn decode_genesis_blocks_config(
    c: &mut JsonCursor<'_>,
    dst: &mut GenesisBlocksConfigBuf,
) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "Blocks") {
            decode_ptr_slice(cur, &mut dst.blocks, decode_genesis_block_config)
        } else {
            cur.skip_value()
        }
    })
}

fn decode_genesis_block_config(
    c: &mut JsonCursor<'_>,
    dst: &mut GenesisBlockConfig,
) -> Result<(), GoJsonError> {
    decode_object(c, |cur, key| {
        if go_json_key_eq(key, "Address") {
            decode_address(cur, &mut dst.address)
        } else if go_json_key_eq(key, "BalanceList") {
            decode_balance_list(cur, &mut dst.balance_list)
        } else {
            cur.skip_value()
        }
    })
}
