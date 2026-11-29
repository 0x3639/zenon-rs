//! Embedded-contract read helpers on [`MomentumStore`] (`chain/momentum/embedded.go`).

use std::collections::HashMap;
use std::sync::Arc;

use num_bigint::BigInt;
use zenon_abi::abi::GoString;
use zenon_abi::definition::{
    get_delegations_list, get_fused_amount, get_pillars_list, get_plasma_variables_with_params,
    get_token_info, read_all_sporks, DelegationInfo, PillarInfo, PlasmaVariables, Spork, TokenInfo,
    ANY_PILLAR_TYPE,
};
use zenon_common::types::{
    sort_pdd_by_weight, Address, ImplementedSpork, PillarDelegation, PillarDelegationDetail,
    ZenonTokenStandard, PILLAR_CONTRACT, PLASMA_CONTRACT, SPORK_CONTRACT, TOKEN_CONTRACT,
};

use crate::error::ChainError;
use crate::store::{Account, Momentum as _};

use super::ledger_store::MomentumStore;

impl MomentumStore {
    pub(crate) fn get_embedded_store(&self, address: Address) -> Arc<dyn Account> {
        self.get_account_store(address)
    }

    pub(crate) fn get_active_pillars_impl(&self) -> Result<Vec<PillarInfo>, ChainError> {
        let sd = self.get_embedded_store(PILLAR_CONTRACT);
        Ok(get_pillars_list(&*sd.storage(), true, ANY_PILLAR_TYPE)?)
    }

    fn get_all_delegations(&self) -> Result<Vec<DelegationInfo>, ChainError> {
        let sd = self.get_embedded_store(PILLAR_CONTRACT);
        Ok(get_delegations_list(&*sd.storage())?)
    }

    fn compute_backers(
        &self,
        infos: &[DelegationInfo],
    ) -> Result<HashMap<GoString, HashMap<Address, BigInt>>, ChainError> {
        let mut balance_map: HashMap<Address, BigInt> = HashMap::with_capacity(infos.len());
        for delegation in infos {
            let balance = self.get_znn_balance(delegation.backer)?;
            balance_map.insert(delegation.backer, balance);
        }

        let mut result: HashMap<GoString, HashMap<Address, BigInt>> = HashMap::new();
        for delegation in infos {
            let balance = balance_map
                .get(&delegation.backer)
                .cloned()
                .unwrap_or(BigInt::ZERO);
            result
                .entry(delegation.name.clone())
                .or_default()
                .insert(delegation.backer, balance);
        }
        Ok(result)
    }

    pub(crate) fn compute_pillar_delegations_impl(
        &self,
    ) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        let delegations = self.get_all_delegations()?;
        let mut backers = self.compute_backers(&delegations)?;

        let register_list = self.get_active_pillars_impl()?;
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
                        weight: BigInt::ZERO,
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
            let mut total_balance = BigInt::ZERO;
            for balance in delegators.values() {
                total_balance += balance;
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

    pub(crate) fn get_stake_beneficial_amount_impl(
        &self,
        addr: Address,
    ) -> Result<BigInt, ChainError> {
        let sd = self.get_embedded_store(PLASMA_CONTRACT);
        let fused = get_fused_amount(&*sd.storage(), addr)?;
        Ok(fused.amount)
    }

    pub(crate) fn get_plasma_variables_impl(&self) -> Result<PlasmaVariables, ChainError> {
        let sd = self.get_embedded_store(PLASMA_CONTRACT);
        Ok(get_plasma_variables_with_params(
            &*sd.storage(),
            &self.params,
        )?)
    }

    pub(crate) fn get_token_info_by_ts_impl(
        &self,
        ts: ZenonTokenStandard,
    ) -> Result<TokenInfo, ChainError> {
        let sd = self.get_embedded_store(TOKEN_CONTRACT);
        Ok(get_token_info(&*sd.storage(), ts)?)
    }

    pub(crate) fn get_all_defined_sporks_impl(&self) -> Result<Vec<Spork>, ChainError> {
        let sd = self.get_embedded_store(SPORK_CONTRACT);
        Ok(read_all_sporks(&*sd.storage())?)
    }

    pub(crate) fn is_spork_active_impl(
        &self,
        implemented: &ImplementedSpork,
    ) -> Result<bool, ChainError> {
        let Some(frontier) = self.get_frontier_momentum_impl()? else {
            return Ok(false);
        };
        // Height-1 rule (`PORTING.md` §6.2): IsSporkActive ALWAYS returns false at height 1.
        if frontier.height == 1 {
            return Ok(false);
        }

        let sporks = self.get_all_defined_sporks_impl()?;
        for spork in sporks {
            if spork.activated
                && spork.enforcement_height <= frontier.height
                && spork.id == implemented.spork_id
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
