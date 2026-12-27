//! Embedded-contract read helpers on [`MomentumStore`] (`chain/momentum/embedded.go`).

use std::collections::HashMap;

use zenon_abi::abi::GoString;
use zenon_abi::definition::{
    get_delegations_list, get_fused_amount, get_pillars_list, get_plasma_variables_with_params,
    get_spork_info_by_id, get_token_info, read_all_sporks, DelegationInfo, PillarInfo,
    PlasmaVariables, Spork, TokenInfo, ANY_PILLAR_TYPE,
};
use zenon_common::math::{I512, U256};
use zenon_common::storage::KvRead;
use zenon_common::types::{
    sort_pdd_by_weight, Address, ImplementedSpork, PillarDelegation, PillarDelegationDetail,
    ZenonTokenStandard, PILLAR_CONTRACT, PLASMA_CONTRACT, SPORK_CONTRACT, TOKEN_CONTRACT,
};

use crate::error::ChainError;
use crate::store::read_frontier_identifier;

use super::ledger_store::MomentumStore;

impl<S: KvRead> MomentumStore<S> {
    /// Returns all active registered pillars from `PILLAR_CONTRACT` storage.
    pub fn get_active_pillars(&self) -> Result<Vec<PillarInfo>, ChainError> {
        let storage = self.account_storage(PILLAR_CONTRACT);
        Ok(get_pillars_list(&storage, true, ANY_PILLAR_TYPE)?)
    }

    fn get_all_delegations(&self) -> Result<Vec<DelegationInfo>, ChainError> {
        let storage = self.account_storage(PILLAR_CONTRACT);
        Ok(get_delegations_list(&storage)?)
    }

    fn compute_backers(
        &self,
        infos: &[DelegationInfo],
    ) -> Result<HashMap<GoString, HashMap<Address, I512>>, ChainError> {
        let mut balance_map: HashMap<Address, I512> = HashMap::with_capacity(infos.len());
        for delegation in infos {
            let balance = self.get_znn_balance(delegation.backer)?;
            balance_map.insert(delegation.backer, I512::from_uint(balance.widen::<8>()));
        }

        let mut result: HashMap<GoString, HashMap<Address, I512>> = HashMap::new();
        for delegation in infos {
            let balance = balance_map
                .get(&delegation.backer)
                .copied()
                .unwrap_or(I512::ZERO);
            result
                .entry(delegation.name.clone())
                .or_default()
                .insert(delegation.backer, balance);
        }
        Ok(result)
    }

    /// Computes delegated weights per active pillar (`NUMERIC_BOUNDS.md` Site #71, accumulated
    /// in [`I512`]) and sorts descending by weight then ascending by pillar name.
    pub fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        let delegations = self.get_all_delegations()?;
        let mut backers = self.compute_backers(&delegations)?;

        let register_list = self.get_active_pillars()?;
        let mut pillar_delegation_details: Vec<(GoString, PillarDelegationDetail)> =
            Vec::with_capacity(register_list.len());
        for registration in register_list {
            let raw_name = registration.name.clone();
            pillar_delegation_details.push((
                raw_name,
                PillarDelegationDetail {
                    delegation: PillarDelegation {
                        name: registration.name.to_string(),
                        producing: registration.block_producing_address,
                        weight: I512::ZERO,
                    },
                    backers: HashMap::new(),
                },
            ));
        }

        for (pillar_name, delegators) in backers.drain() {
            // Find matching active registration (matching Go's last-match linear scan).
            let mut matched_idx = None;
            for (idx, (raw_name, _)) in pillar_delegation_details.iter().enumerate() {
                if *raw_name == pillar_name {
                    matched_idx = Some(idx);
                }
            }
            let Some(idx) = matched_idx else {
                continue;
            };
            let mut total_balance = I512::ZERO;
            for &balance in delegators.values() {
                total_balance = total_balance
                    .checked_add(balance)
                    .ok_or_else(|| ChainError::Other("pillar delegation weight overflow".into()))?;
            }
            let detail = &mut pillar_delegation_details[idx].1;
            detail.delegation.weight = total_balance;
            detail.backers = delegators;
        }

        let mut details: Vec<PillarDelegationDetail> = pillar_delegation_details
            .into_iter()
            .map(|(_, d)| d)
            .collect();
        sort_pdd_by_weight(&mut details);
        Ok(details)
    }

    /// Returns total fused QSR beneficial to `addr` from `PLASMA_CONTRACT` storage.
    pub fn get_stake_beneficial_amount(&self, addr: Address) -> Result<U256, ChainError> {
        let storage = self.account_storage(PLASMA_CONTRACT);
        let fused = get_fused_amount(&storage, addr)?;
        if fused.amount.is_negative() {
            return Err(ChainError::Other(format!(
                "negative fused amount for {addr}: {}",
                fused.amount
            )));
        }
        fused.amount.mag.try_narrow::<4>().ok_or_else(|| {
            ChainError::Other(format!(
                "fused amount for {addr} exceeds 256 bits: {}",
                fused.amount
            ))
        })
    }

    /// Reads Dynamic Plasma variables from `PLASMA_CONTRACT` storage (falling back to params defaults).
    pub fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError> {
        let storage = self.account_storage(PLASMA_CONTRACT);
        Ok(get_plasma_variables_with_params(&storage, &self.params)?)
    }

    /// Reads token metadata for `ts` from `TOKEN_CONTRACT` storage.
    pub fn get_token_info_by_ts(&self, ts: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
        let storage = self.account_storage(TOKEN_CONTRACT);
        Ok(get_token_info(&storage, ts)?)
    }

    /// Returns all defined sporks stored in `SPORK_CONTRACT` storage.
    pub fn get_all_defined_sporks(&self) -> Result<Vec<Spork>, ChainError> {
        let storage = self.account_storage(SPORK_CONTRACT);
        Ok(read_all_sporks(&storage)?)
    }

    /// Returns the sporks in force at the frontier height (go-zenon-v1
    /// `MomentumStore.EnforcedSporks`). There are none at height 1, and none are read.
    pub fn get_enforced_sporks(&self) -> Result<Vec<Spork>, ChainError> {
        let height = read_frontier_identifier(&self.kv)?.height;
        if height <= 1 {
            return Ok(Vec::new());
        }
        let mut sporks = self.get_all_defined_sporks()?;
        sporks.retain(|spork| spork.activated && spork.enforcement_height <= height);
        Ok(sporks)
    }

    /// Returns whether `implemented` is active at the frontier height (go-zenon-v1
    /// `MomentumStore.IsSporkActiveErr`). It never is at height 1 (`PORTING.md` §6.2).
    ///
    /// Two reads by key: this is asked for every momentum until libp2p is active.
    pub fn is_spork_active(&self, implemented: &ImplementedSpork) -> Result<bool, ChainError> {
        let height = read_frontier_identifier(&self.kv)?.height;
        if height <= 1 {
            return Ok(false);
        }
        let storage = self.account_storage(SPORK_CONTRACT);
        let spork = get_spork_info_by_id(&storage, implemented.spork_id)?;
        Ok(spork.is_some_and(|spork| spork.activated && spork.enforcement_height <= height))
    }
}
