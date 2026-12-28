//! Genesis configuration consistency checks: port of go-zenon-v1 `internal/genesis/check.go`.
//!
//! The order of the checks decides which problem is reported first, so it follows Go.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use zenon_abi::constants::{COST_PER_FUSION_UNIT, FUSE_MIN_AMOUNT, PILLAR_STAKE_AMOUNT};
use zenon_common::go_fmt::go_quote;
use zenon_common::math::U256;
use zenon_common::params::ALPHANET_CHAIN_IDENTIFIER;
use zenon_common::types::{
    Address, ZenonTokenStandard, PILLAR_CONTRACT, PLASMA_CONTRACT, QSR_TOKEN_STANDARD,
    SWAP_CONTRACT, ZNN_TOKEN_STANDARD,
};

use crate::config::{
    GenesisConfig, PillarContractConfig, PlasmaContractConfig, SporkConfig, SwapContractConfig,
    TokenContractConfig,
};
use crate::errors::{GenesisError, GenesisErrorKind as Kind};

/// Balances of every genesis block, and their sum per token.
struct Balances<'a> {
    by_address: HashMap<Address, &'a BTreeMap<ZenonTokenStandard, U256>>,
    distributed: BTreeMap<ZenonTokenStandard, U256>,
}

impl<'a> Balances<'a> {
    fn collect(g: &'a GenesisConfig) -> Result<Self, GenesisError> {
        let mut balances = Self {
            by_address: HashMap::new(),
            distributed: BTreeMap::new(),
        };
        let blocks = g.genesis_blocks.iter().flat_map(|config| &config.blocks);
        for (i, block) in blocks.enumerate() {
            let block = block
                .as_ref()
                .ok_or_else(|| GenesisError::at(Kind::NilGenesisBlock, i))?;
            let address = block.address;
            if balances
                .by_address
                .insert(address, &block.balance_list)
                .is_some()
            {
                return Err(GenesisError::with(Kind::DuplicateGenesisAddress, address));
            }
            for (&zts, &amount) in &block.balance_list {
                if zts == ZenonTokenStandard::ZERO {
                    return Err(GenesisError::with(
                        Kind::UndeclaredTokenStandard,
                        format_args!("zero token standard on {address}"),
                    ));
                }
                let sum = balances.distributed.entry(zts).or_insert(U256::ZERO);
                *sum = sum
                    .checked_add(amount)
                    .ok_or_else(|| GenesisError::with(Kind::SupplyOverflow, zts))?;
            }
        }
        Ok(balances)
    }

    fn of(&self, address: Address, zts: ZenonTokenStandard) -> U256 {
        self.by_address
            .get(&address)
            .and_then(|balances| balances.get(&zts))
            .copied()
            .unwrap_or(U256::ZERO)
    }

    /// Refuses any token but `allowed` on the contract at `address`.
    fn check_contract_tokens(
        &self,
        address: Address,
        name: &str,
        allowed: &[ZenonTokenStandard],
    ) -> Result<(), GenesisError> {
        let held = self.by_address.get(&address).into_iter();
        match held.flat_map(|b| b.keys()).find(|t| !allowed.contains(t)) {
            Some(zts) => Err(GenesisError::with(
                Kind::InvalidContractBalance,
                format_args!("{name} holds {zts}"),
            )),
            None => Ok(()),
        }
    }
}

/// Validates presence, uniqueness and supply conservation of `g` (`genesis.CheckGenesis`).
pub fn check_genesis(g: Option<&GenesisConfig>) -> Result<(), GenesisError> {
    let g = g.ok_or_else(|| GenesisError::new(Kind::NilGenesisConfig))?;
    fn section<T>(section: Option<&T>, missing: Kind) -> Result<&T, GenesisError> {
        section.ok_or_else(|| GenesisError::new(missing))
    }
    section(g.spork_address.as_ref(), Kind::MissingSporkAddress)?;
    section(g.genesis_blocks.as_ref(), Kind::MissingGenesisBlocks)?;
    let tokens = section(g.token_config.as_ref(), Kind::MissingTokenConfig)?;
    let pillars = section(g.pillar_config.as_ref(), Kind::MissingPillarConfig)?;
    let plasma = section(g.plasma_config.as_ref(), Kind::MissingPlasmaConfig)?;
    let swap = section(g.swap_config.as_ref(), Kind::MissingSwapConfig)?;

    let balances = Balances::collect(g)?;
    check_plasma(g.chain_identifier, plasma, &balances)?;
    check_pillars(pillars, &balances)?;
    check_swap(swap, &balances)?;
    if let Some(sporks) = &g.spork_config {
        check_sporks(sporks)?;
    }
    check_tokens(tokens, &balances)
}

fn check_plasma(
    chain_identifier: u64,
    plasma: &PlasmaContractConfig,
    balances: &Balances<'_>,
) -> Result<(), GenesisError> {
    let mut total = U256::ZERO;
    for (i, fusion) in plasma.fusions.iter().enumerate() {
        let fusion = fusion.as_ref().ok_or_else(|| {
            GenesisError::with(Kind::InvalidFusion, format_args!("nil at index {i}"))
        })?;
        if fusion.owner.is_zero() || fusion.beneficiary.is_zero() {
            return Err(GenesisError::with(
                Kind::InvalidFusion,
                format_args!("zero owner or beneficiary at index {i}"),
            ));
        }
        let (id, amount) = (fusion.id, fusion.amount);
        if amount < FUSE_MIN_AMOUNT {
            return Err(GenesisError::with(
                Kind::InvalidFusionAmount,
                format_args!("fusion {id} has {amount}"),
            ));
        }
        if amount.div_rem_u64(COST_PER_FUSION_UNIT).1 != 0 {
            return Err(GenesisError::with(
                Kind::InvalidFusionAmount,
                format_args!("fusion {id} has non-unit amount {amount}"),
            ));
        }
        total = total
            .checked_add(amount)
            .ok_or_else(|| GenesisError::with(Kind::SupplyOverflow, "fusions"))?;
    }
    check_plasma_variables(chain_identifier, plasma)?;

    let held = balances.of(PLASMA_CONTRACT, QSR_TOKEN_STANDARD);
    if held != total {
        return Err(GenesisError::with(
            Kind::PlasmaBalanceMismatch,
            format_args!("contract={held} fusions={total}"),
        ));
    }
    balances.check_contract_tokens(PLASMA_CONTRACT, "PlasmaContract", &[QSR_TOKEN_STANDARD])
}

/// Refuses `PlasmaConfig.Variables` on Alphanet, whose genesis predates the field, and any value
/// outside the `SetVariables` limits on other chains.
pub(crate) fn check_plasma_variables(
    chain_identifier: u64,
    plasma: &PlasmaContractConfig,
) -> Result<(), GenesisError> {
    let Some(variables) = plasma.variables else {
        return Ok(());
    };
    if chain_identifier == ALPHANET_CHAIN_IDENTIFIER {
        return Err(GenesisError::with(
            Kind::InvalidPlasmaVariables,
            format_args!(
                "PlasmaConfig.Variables is forbidden on Alphanet (chainIdentifier={chain_identifier})"
            ),
        ));
    }
    if !variables.within_limits() {
        return Err(GenesisError::with(
            Kind::InvalidPlasmaVariables,
            "forbidden parameter",
        ));
    }
    Ok(())
}

fn check_pillars(
    config: &PillarContractConfig,
    balances: &Balances<'_>,
) -> Result<(), GenesisError> {
    let mut total = U256::ZERO;
    let mut producers = HashSet::new();
    for (i, pillar) in config.pillars.iter().enumerate() {
        let invalid = |detail: &str| {
            GenesisError::with(Kind::InvalidPillar, format_args!("{detail} at index {i}"))
        };
        let pillar = pillar.as_ref().ok_or_else(|| invalid("nil"))?;
        if pillar.name.is_empty() {
            return Err(invalid("empty name"));
        }
        let name = go_quote(&pillar.name.to_string());
        if pillar.block_producing_address.is_zero()
            || pillar.reward_withdraw_address.is_zero()
            || pillar.stake_address.is_zero()
        {
            return Err(GenesisError::with(
                Kind::InvalidPillar,
                format_args!("zero address on pillar {name}"),
            ));
        }
        if !producers.insert(pillar.block_producing_address) {
            return Err(GenesisError::with(
                Kind::DuplicatePillarProducer,
                pillar.block_producing_address,
            ));
        }
        if pillar.amount != PILLAR_STAKE_AMOUNT {
            return Err(GenesisError::with(
                Kind::InvalidPillarAmount,
                format_args!("pillar {name} has {}", pillar.amount),
            ));
        }
        total = total
            .checked_add(pillar.amount)
            .ok_or_else(|| GenesisError::with(Kind::SupplyOverflow, "pillars"))?;
    }

    let mut backers = HashSet::new();
    for (i, delegation) in config.delegations.iter().enumerate() {
        let delegation = delegation
            .as_ref()
            .filter(|d| !d.backer.is_zero() && !d.name.is_empty())
            .ok_or_else(|| GenesisError::at(Kind::InvalidDelegation, i))?;
        if !backers.insert(delegation.backer) {
            return Err(GenesisError::with(
                Kind::DuplicateDelegation,
                delegation.backer,
            ));
        }
    }

    let mut legacy = HashSet::new();
    for (i, entry) in config.legacy_entries.iter().enumerate() {
        let entry = entry
            .as_ref()
            .filter(|e| e.pillar_count != 0)
            .ok_or_else(|| GenesisError::at(Kind::InvalidLegacyPillar, i))?;
        if !legacy.insert(entry.key_id_hash) {
            return Err(GenesisError::with(
                Kind::DuplicateLegacyPillar,
                entry.key_id_hash,
            ));
        }
    }

    let held = balances.of(PILLAR_CONTRACT, ZNN_TOKEN_STANDARD);
    if held != total {
        return Err(GenesisError::with(
            Kind::PillarBalanceMismatch,
            format_args!("contract={held} pillars={total}"),
        ));
    }
    balances.check_contract_tokens(PILLAR_CONTRACT, "PillarContract", &[ZNN_TOKEN_STANDARD])
}

fn check_swap(config: &SwapContractConfig, balances: &Balances<'_>) -> Result<(), GenesisError> {
    let swap_tokens = [ZNN_TOKEN_STANDARD, QSR_TOKEN_STANDARD];
    for (zts, name) in swap_tokens.into_iter().zip(["ZNN", "QSR"]) {
        let held = balances.of(SWAP_CONTRACT, zts);
        if !held.is_zero() {
            return Err(GenesisError::with(
                Kind::SwapBalanceNonZero,
                format_args!("{name}={held}"),
            ));
        }
    }
    balances.check_contract_tokens(SWAP_CONTRACT, "SwapContract", &swap_tokens)?;

    let mut seen = HashSet::new();
    for (i, entry) in config.entries.iter().enumerate() {
        let entry = entry.as_ref().ok_or_else(|| {
            GenesisError::with(Kind::InvalidSwapEntry, format_args!("nil at index {i}"))
        })?;
        if !seen.insert(entry.key_id_hash) {
            return Err(GenesisError::with(
                Kind::DuplicateSwapEntry,
                entry.key_id_hash,
            ));
        }
    }
    Ok(())
}

fn check_sporks(config: &SporkConfig) -> Result<(), GenesisError> {
    let mut seen = HashSet::new();
    for (i, spork) in config.sporks.iter().flatten().enumerate() {
        let spork = spork.as_ref().ok_or_else(|| {
            GenesisError::with(Kind::InvalidSpork, format_args!("nil at index {i}"))
        })?;
        if !seen.insert(spork.id) {
            return Err(GenesisError::with(Kind::DuplicateSporkId, spork.id));
        }
    }
    Ok(())
}

fn check_tokens(config: &TokenContractConfig, balances: &Balances<'_>) -> Result<(), GenesisError> {
    let mut declared = BTreeSet::new();
    for (i, token) in config.tokens.iter().enumerate() {
        let token = token
            .as_ref()
            .filter(|t| t.token_standard != ZenonTokenStandard::ZERO)
            .ok_or_else(|| GenesisError::at(Kind::InvalidToken, i))?;
        let (zts, total) = (token.token_standard, token.total_supply);
        if !declared.insert(zts) {
            return Err(GenesisError::with(Kind::DuplicateTokenStandard, zts));
        }
        if total > token.max_supply {
            return Err(GenesisError::with(
                Kind::TokenSupplyExceedsMax,
                format_args!("{zts} total={total} max={}", token.max_supply),
            ));
        }
        let distributed = balances
            .distributed
            .get(&zts)
            .copied()
            .unwrap_or(U256::ZERO);
        if total != distributed {
            return Err(GenesisError::with(
                Kind::TokenSupplyMismatch,
                format_args!("{zts} total={total} distributed={distributed}"),
            ));
        }
    }
    match balances.distributed.keys().find(|t| !declared.contains(t)) {
        Some(zts) => Err(GenesisError::with(Kind::UndeclaredTokenStandard, zts)),
        None => Ok(()),
    }
}
