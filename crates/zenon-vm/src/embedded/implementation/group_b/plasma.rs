//! Plasma embedded-contract implementation (`Fuse`, `CancelFuse`, `SetVariables`).
//!
//! 1:1 port of Go `vm/embedded/implementation/plasma.go`, including Bend fault-injection hooks
//! `fusion-cancel-keeps-entry` and `plasma-cancel-keeps-fused` strictly gated behind
//! `#[cfg(feature = "bend-faults")]`.

use num_bigint::{BigInt, Sign};
use num_traits::Zero;
use zenon_abi::constants::{PlasmaTable, VmError, COST_PER_FUSION_UNIT, FUSE_MIN_AMOUNT};
use zenon_abi::definition::{
    self, DefinitionError, FusionInfo, PlasmaVariables, ABI_PLASMA,
    FUSED_PLASMA_TARGET_LOWER_LIMIT, MAX_BASE_PLASMA_IN_MOMENTUM_LOWER_LIMIT,
    MAX_BASE_PLASMA_IN_MOMENTUM_UPPER_LIMIT, MAX_PRICE_CHANGE_PERCENT_LOWER_LIMIT,
    MAX_PRICE_CHANGE_PERCENT_UPPER_LIMIT, POW_PLASMA_TARGET_LOWER_LIMIT,
    PRICE_CHANGE_DENOMINATOR_LOWER_LIMIT, PRICE_CHANGE_DENOMINATOR_UPPER_LIMIT,
};
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash, PLASMA_CONTRACT, QSR_TOKEN_STANDARD};
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::bend_faults;
use crate::embedded::EmbeddedMethod;
use crate::error::{VmExecError, VmResult};
use crate::vm_context::AccountVmContext;

fn check_community_spork_address_validity(context: &dyn AccountVmContext) -> VmResult<()> {
    let frontier_momentum = deal_with_err(context.get_frontier_momentum())
        .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
    let height = frontier_momentum.identifier().height;
    if definition::is_community_spork_height_authorized(height, context.params()) {
        Ok(())
    } else {
        Err(VmError::PermissionDenied.into())
    }
}

/// `Fuse` embedded method (`implementation.FuseMethod`): locks sent QSR to generate plasma for a
/// beneficiary address until the entry expires and is cancelled via `CancelFuse`.
#[derive(Debug, Clone, Copy)]
pub struct FuseMethod {
    pub method_name: &'static str,
}

impl FuseMethod {
    fn unpack(&self, data: &[u8]) -> VmResult<Address> {
        let mut vals = ABI_PLASMA
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let addr = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_address()
            .map_err(|_| VmError::UnpackError)?;
        Ok(addr)
    }
}

impl EmbeddedMethod for FuseMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let beneficiary = self.unpack(&block.data)?;

        // Make sure users send QSR and at least FuseMinAmount.
        if block.token_standard != QSR_TOKEN_STANDARD || block.amount < *FUSE_MIN_AMOUNT {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        // Make sure users send a whole multiple of CostPerFusionUnit.
        if !(&block.amount % BigInt::from(COST_PER_FUSION_UNIT)).is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_PLASMA.pack_method(self.method_name, &[beneficiary.into()])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let beneficiary = deal_with_err(self.unpack(&send_block.data));
        let momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;

        let storage = context.storage();
        let fusion_info = FusionInfo {
            owner: send_block.address,
            id: send_block.hash,
            amount: send_block.amount.clone(),
            beneficiary,
            expiration_height: momentum
                .height
                .saturating_add(context.params().fuse_expiration),
        };
        deal_with_err(fusion_info.save(&*storage));

        let mut fused = deal_with_err(definition::get_fused_amount(&*storage, beneficiary));
        fused.amount += &send_block.amount;
        deal_with_err(fused.save(&*storage));

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "plasma",
            id = %fusion_info.id,
            owner = %fusion_info.owner,
            beneficiary = %fused.beneficiary,
            amount = %fusion_info.amount,
            total_fused = %fused.amount,
            expiration_height = fusion_info.expiration_height,
            "fused new entry"
        );
        Ok(Vec::new())
    }
}

/// `CancelFuse` embedded method (`implementation.CancelFuseMethod`): dissolves one of the sender's
/// expired fusion entries and refunds its QSR.
#[derive(Debug, Clone, Copy)]
pub struct CancelFuseMethod {
    pub method_name: &'static str,
}

impl CancelFuseMethod {
    fn unpack(&self, data: &[u8]) -> VmResult<Hash> {
        let mut vals = ABI_PLASMA
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let id = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_hash()
            .map_err(|_| VmError::UnpackError)?;
        Ok(id)
    }
}

impl EmbeddedMethod for CancelFuseMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let id = self.unpack(&block.data)?;

        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_PLASMA.pack_method(self.method_name, &[id.into()])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let id = deal_with_err(self.unpack(&send_block.data));
        let momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;

        let storage = context.storage();
        let fusion_info = match definition::get_fusion_info(&*storage, send_block.address, id) {
            Ok(info) => info,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err(err)),
        };

        if fusion_info.expiration_height > momentum.height {
            return Err(VmError::RevokeNotDue.into());
        }

        let mut fused = deal_with_err(definition::get_fused_amount(
            &*storage,
            fusion_info.beneficiary,
        ));
        if !bend_faults::is_fault_armed(bend_faults::PLASMA_CANCEL_KEEPS_FUSED) {
            fused.amount -= &fusion_info.amount;

            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "plasma",
                id = %fusion_info.id,
                beneficiary = %fused.beneficiary,
                remaining = %fused.amount,
                "canceled fusion entry"
            );

            if fused.amount.is_zero() {
                deal_with_err(fused.delete(&*storage));
            } else {
                deal_with_err(fused.save(&*storage));
            }
        }

        if !bend_faults::is_fault_armed(bend_faults::FUSION_CANCEL_KEEPS_ENTRY) {
            deal_with_err(fusion_info.delete(&*storage));
        }

        Ok(vec![AccountBlock {
            address: PLASMA_CONTRACT,
            to_address: send_block.address,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: fusion_info.amount,
            token_standard: QSR_TOKEN_STANDARD,
            data: Vec::new(),
            ..Default::default()
        }])
    }
}

/// `SetVariables` embedded method (`implementation.SetVariablesMethod`): replaces the on-chain
/// `PlasmaVariables` driving Dynamic Plasma (active once `DynamicPlasmaSpork` is enforced).
#[derive(Debug, Clone, Copy)]
pub struct SetVariablesMethod {
    pub method_name: &'static str,
}

impl SetVariablesMethod {
    fn unpack(&self, data: &[u8]) -> VmResult<PlasmaVariables> {
        let mut vals = ABI_PLASMA
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let max_base_plasma_in_momentum = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_u64()
            .map_err(|_| VmError::UnpackError)?;
        let fused_plasma_target = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_u64()
            .map_err(|_| VmError::UnpackError)?;
        let pow_plasma_target = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_u64()
            .map_err(|_| VmError::UnpackError)?;
        let max_price_change_percent = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_u8()
            .map_err(|_| VmError::UnpackError)?;
        let price_change_denominator = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_u8()
            .map_err(|_| VmError::UnpackError)?;
        Ok(PlasmaVariables {
            max_base_plasma_in_momentum,
            fused_plasma_target,
            pow_plasma_target,
            max_price_change_percent,
            price_change_denominator,
        })
    }
}

impl EmbeddedMethod for SetVariablesMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        params: &ProtocolParams,
    ) -> VmResult<()> {
        let is_spork = params.spork_address == Some(block.address);
        let is_community = block.address == params.community_spork_address;
        if !is_spork && !is_community {
            return Err(VmError::PermissionDenied.into());
        }

        let param = self.unpack(&block.data)?;

        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        if param.max_base_plasma_in_momentum > MAX_BASE_PLASMA_IN_MOMENTUM_UPPER_LIMIT {
            return Err(VmError::ForbiddenParam.into());
        }

        if param.max_base_plasma_in_momentum < MAX_BASE_PLASMA_IN_MOMENTUM_LOWER_LIMIT {
            return Err(VmError::ForbiddenParam.into());
        }

        if param.fused_plasma_target > param.max_base_plasma_in_momentum
            || param.pow_plasma_target
                > param.max_base_plasma_in_momentum - param.fused_plasma_target
        {
            return Err(VmError::ForbiddenParam.into());
        }

        if param.fused_plasma_target < FUSED_PLASMA_TARGET_LOWER_LIMIT {
            return Err(VmError::ForbiddenParam.into());
        }

        if param.pow_plasma_target < POW_PLASMA_TARGET_LOWER_LIMIT {
            return Err(VmError::ForbiddenParam.into());
        }

        if param.max_price_change_percent > MAX_PRICE_CHANGE_PERCENT_UPPER_LIMIT {
            return Err(VmError::ForbiddenParam.into());
        }

        if param.max_price_change_percent < MAX_PRICE_CHANGE_PERCENT_LOWER_LIMIT {
            return Err(VmError::ForbiddenParam.into());
        }

        if param.price_change_denominator > PRICE_CHANGE_DENOMINATOR_UPPER_LIMIT {
            return Err(VmError::ForbiddenParam.into());
        }

        if param.price_change_denominator < PRICE_CHANGE_DENOMINATOR_LOWER_LIMIT {
            return Err(VmError::ForbiddenParam.into());
        }

        block.data = ABI_PLASMA.pack_method(
            self.method_name,
            &[
                param.max_base_plasma_in_momentum.into(),
                param.fused_plasma_target.into(),
                param.pow_plasma_target.into(),
                param.max_price_change_percent.into(),
                param.price_change_denominator.into(),
            ],
        )?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        if send_block.address == context.params().community_spork_address {
            check_community_spork_address_validity(context)?;
        }

        let param = self.unpack(&send_block.data)?;
        let storage = context.storage();
        let mut variables =
            definition::get_plasma_variables_with_params(&*storage, context.params())?;

        variables.max_base_plasma_in_momentum = param.max_base_plasma_in_momentum;
        variables.fused_plasma_target = param.fused_plasma_target;
        variables.pow_plasma_target = param.pow_plasma_target;
        variables.max_price_change_percent = param.max_price_change_percent;
        variables.price_change_denominator = param.price_change_denominator;
        deal_with_err(variables.save(&*storage));

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "plasma",
            ?variables,
            "plasma variables updated"
        );
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    use zenon_abi::constants::{ALPHANET_PLASMA_TABLE, DECIMALS};
    use zenon_abi::definition::{
        CANCEL_FUSE_METHOD_NAME, FUSE_METHOD_NAME, SET_VARIABLES_METHOD_NAME,
    };
    use zenon_chain::account::new_account_store;
    use zenon_chain::store::{Account, AccountMailbox, Cache, Genesis, Momentum};
    use zenon_chain::ChainError;
    use zenon_common::db::{new_mem_db, Db, Patch};
    use zenon_common::ticker::{new_ticker, Ticker};
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{
        AccountHeader, HashHeight, ImplementedSpork, PillarDelegationDetail, ZenonTokenStandard,
        ZNN_TOKEN_STANDARD,
    };
    use zenon_consensus::{ConsensusError, EpochStats, PillarReader};
    use zenon_nom::{DetailedMomentum, Momentum as NomMomentum, MomentumTransaction};

    use crate::vm_context::new_account_context_with_params;

    use super::*;

    struct TestMomentumStore {
        frontier: NomMomentum,
    }

    impl Genesis for TestMomentumStore {
        fn chain_identifier(&self) -> u64 {
            1
        }
        fn is_genesis_momentum(&self, _: Hash) -> bool {
            false
        }
        fn get_genesis_momentum(&self) -> NomMomentum {
            self.frontier.clone()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            MomentumTransaction::new(self.frontier.clone(), Patch::new())
        }
        fn get_spork_address(&self) -> Option<Address> {
            None
        }
    }

    impl Momentum for TestMomentumStore {
        fn identifier(&self) -> HashHeight {
            self.frontier.identifier()
        }
        fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
            Ok(Some(self.frontier.clone()))
        }
        fn get_momentum_by_hash(&self, _: Hash) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn get_momentum_by_height(&self, _: u64) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn get_account_block(&self, _: AccountHeader) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_frontier_account_block(
            &self,
            _: Address,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_block_by_hash(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_block_by_height(
            &self,
            _: Address,
            _: u64,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_blocks_by_height(
            &self,
            _: Address,
            _: u64,
            _: u64,
        ) -> Result<Vec<AccountBlock>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentums_by_hash(
            &self,
            _: Hash,
            _: bool,
            _: u64,
        ) -> Result<Vec<NomMomentum>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentums_by_height(
            &self,
            _: u64,
            _: bool,
            _: u64,
        ) -> Result<Vec<NomMomentum>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentum_before_time(
            &self,
            _: SystemTime,
        ) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn prefetch_momentum(&self, _: &NomMomentum) -> Result<DetailedMomentum, ChainError> {
            unreachable!()
        }
        fn get_block_which_receives(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_block_confirmation_height(&self, _: Hash) -> Result<u64, ChainError> {
            Ok(0)
        }
        fn get_all_defined_sporks(&self) -> Result<Vec<definition::Spork>, ChainError> {
            Ok(Vec::new())
        }
        fn get_active_pillars(&self) -> Result<Vec<definition::PillarInfo>, ChainError> {
            Ok(Vec::new())
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(false)
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError> {
            Ok(PlasmaVariables::default())
        }
        fn get_token_info_by_ts(
            &self,
            _: ZenonTokenStandard,
        ) -> Result<definition::TokenInfo, ChainError> {
            unreachable!()
        }
        fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
            Ok(Vec::new())
        }
        fn get_account_store(&self, _: Address) -> Arc<dyn Account> {
            unreachable!()
        }
        fn get_account_db(&self, _: Address) -> Arc<dyn Db> {
            unreachable!()
        }
        fn get_account_mailbox(&self, _: Address) -> Arc<dyn AccountMailbox> {
            unreachable!()
        }
        fn snapshot(&self) -> Arc<dyn Momentum> {
            unreachable!()
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
        fn add_account_block_transaction(
            &self,
            _: AccountHeader,
            _: Option<&Patch>,
        ) -> Result<(), ChainError> {
            Ok(())
        }
    }

    struct DummyPillarReader;

    impl PillarReader for DummyPillarReader {
        fn get_pillar_weights(&self) -> Result<HashMap<String, BigInt>, ConsensusError> {
            Ok(HashMap::new())
        }
        fn epoch_ticker(&self) -> Arc<dyn Ticker> {
            Arc::new(new_ticker(
                unix_secs_to_system_time(0),
                Duration::from_secs(1),
            ))
        }
        fn epoch_stats(&self, _: u64) -> Result<Option<EpochStats>, ConsensusError> {
            Ok(None)
        }
        fn get_pillar_delegations_by_epoch(
            &self,
            _: u64,
        ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
            Ok(HashMap::new())
        }
    }

    struct DummyCache;

    impl Cache for DummyCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_chain_plasma(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(false)
        }
        fn apply_momentum(&self, _: &DetailedMomentum, _: &Patch) -> Result<(), ChainError> {
            Ok(())
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
    }

    fn make_plasma_ctx(
        height: u64,
        params: Arc<ProtocolParams>,
        account_db: Arc<dyn Db>,
    ) -> crate::vm_context::AccountVmContextImpl {
        let m = NomMomentum {
            height,
            timestamp_unix: 1000,
            timestamp: Some(unix_secs_to_system_time(1000)),
            ..Default::default()
        };
        new_account_context_with_params(
            Some(Arc::new(TestMomentumStore { frontier: m })),
            Some(new_account_store(PLASMA_CONTRACT, account_db)),
            Some(Arc::new(DummyCache)),
            Some(Arc::new(DummyPillarReader)),
            params,
        )
    }

    #[test]
    fn fuse_and_cancel_lifecycle() {
        let fuse = FuseMethod {
            method_name: FUSE_METHOD_NAME,
        };
        let cancel = CancelFuseMethod {
            method_name: CANCEL_FUSE_METHOD_NAME,
        };
        assert_eq!(
            fuse.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_simple
        );
        assert_eq!(
            cancel.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_w_withdraw
        );

        let owner = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let beneficiary = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let params = Arc::new(ProtocolParams::alphanet().with_fuse_expiration(10));
        let db = new_mem_db();

        // Validation rejects wrong token, below minimum, and non-multiple of CostPerFusionUnit.
        let mut bad = AccountBlock {
            address: owner,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: BigInt::from(10 * DECIMALS),
            data: ABI_PLASMA.pack_method_panic(FUSE_METHOD_NAME, &[beneficiary.into()]),
            ..Default::default()
        };
        assert!(fuse
            .validate_send_block(&mut bad, &params)
            .unwrap_err()
            .is_vm_error(VmError::InvalidTokenOrAmount));

        bad.token_standard = QSR_TOKEN_STANDARD;
        bad.amount = BigInt::from(9 * DECIMALS);
        assert!(fuse
            .validate_send_block(&mut bad, &params)
            .unwrap_err()
            .is_vm_error(VmError::InvalidTokenOrAmount));

        bad.amount = BigInt::from(10 * DECIMALS + 1);
        assert!(fuse
            .validate_send_block(&mut bad, &params)
            .unwrap_err()
            .is_vm_error(VmError::InvalidTokenOrAmount));

        // Valid fuse at height 5 -> expires at 5 + 10 = 15.
        let mut ctx = make_plasma_ctx(5, Arc::clone(&params), Arc::clone(&db));
        let fuse_id = Hash::new(b"fuse-1");
        let mut fuse_send = AccountBlock {
            address: owner,
            hash: fuse_id,
            token_standard: QSR_TOKEN_STANDARD,
            amount: BigInt::from(50 * DECIMALS),
            data: ABI_PLASMA.pack_method_panic(FUSE_METHOD_NAME, &[beneficiary.into()]),
            ..Default::default()
        };
        let blocks = fuse.receive_block(&mut ctx, &mut fuse_send).unwrap();
        assert!(blocks.is_empty());

        let stored = definition::get_fusion_info(&*ctx.storage(), owner, fuse_id).unwrap();
        assert_eq!(stored.expiration_height, 15);
        assert_eq!(stored.beneficiary, beneficiary);
        assert_eq!(
            definition::get_fused_amount(&*ctx.storage(), beneficiary)
                .unwrap()
                .amount,
            BigInt::from(50 * DECIMALS)
        );

        // Cancel by non-owner fails with DataNonExistent.
        let mut ctx_early = make_plasma_ctx(14, Arc::clone(&params), Arc::clone(&db));
        let mut other_cancel = AccountBlock {
            address: beneficiary,
            amount: BigInt::ZERO,
            data: ABI_PLASMA.pack_method_panic(CANCEL_FUSE_METHOD_NAME, &[fuse_id.into()]),
            ..Default::default()
        };
        assert!(cancel
            .receive_block(&mut ctx_early, &mut other_cancel)
            .unwrap_err()
            .is_vm_error(VmError::DataNonExistent));

        // Cancel at height 14 fails with RevokeNotDue.
        let mut owner_cancel = AccountBlock {
            address: owner,
            amount: BigInt::ZERO,
            data: ABI_PLASMA.pack_method_panic(CANCEL_FUSE_METHOD_NAME, &[fuse_id.into()]),
            ..Default::default()
        };
        assert!(cancel
            .receive_block(&mut ctx_early, &mut owner_cancel)
            .unwrap_err()
            .is_vm_error(VmError::RevokeNotDue));

        // Cancel at height 15 succeeds, deletes entry and fused amount, refunds QSR.
        let mut ctx_due = make_plasma_ctx(15, Arc::clone(&params), Arc::clone(&db));
        let refund_blocks = cancel
            .receive_block(&mut ctx_due, &mut owner_cancel)
            .unwrap();
        assert_eq!(refund_blocks.len(), 1);
        assert_eq!(refund_blocks[0].to_address, owner);
        assert_eq!(refund_blocks[0].token_standard, QSR_TOKEN_STANDARD);
        assert_eq!(refund_blocks[0].amount, BigInt::from(50 * DECIMALS));
        assert!(matches!(
            definition::get_fusion_info(&*ctx_due.storage(), owner, fuse_id),
            Err(DefinitionError::Vm(VmError::DataNonExistent))
        ));
        assert_eq!(
            definition::get_fused_amount(&*ctx_due.storage(), beneficiary)
                .unwrap()
                .amount,
            BigInt::ZERO
        );
    }

    #[test]
    fn set_variables_authorization_windows_and_bounds() {
        let method = SetVariablesMethod {
            method_name: SET_VARIABLES_METHOD_NAME,
        };
        let spork_addr = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let random_addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let params = Arc::new(
            ProtocolParams::alphanet()
                .with_spork_address(Some(spork_addr))
                .with_community_spork_window(100, 200)
                .with_community_spork_renewal_window(300, 400),
        );
        let community_addr = params.community_spork_address;

        let valid_data = ABI_PLASMA.pack_method_panic(
            SET_VARIABLES_METHOD_NAME,
            &[
                4_200_000u64.into(),
                1_050_000u64.into(),
                1_050_000u64.into(),
                10u8.into(),
                20u8.into(),
            ],
        );

        // Unauthorized caller rejected statically.
        let mut blk = AccountBlock {
            address: random_addr,
            amount: BigInt::ZERO,
            data: valid_data.clone(),
            ..Default::default()
        };
        assert!(method
            .validate_send_block(&mut blk, &params)
            .unwrap_err()
            .is_vm_error(VmError::PermissionDenied));

        // Targets exceeding ceiling rejected with ForbiddenParam.
        let mut bad_targets = AccountBlock {
            address: spork_addr,
            amount: BigInt::ZERO,
            data: ABI_PLASMA.pack_method_panic(
                SET_VARIABLES_METHOD_NAME,
                &[
                    4_200_000u64.into(),
                    3_000_000u64.into(),
                    2_000_000u64.into(),
                    10u8.into(),
                    20u8.into(),
                ],
            ),
            ..Default::default()
        };
        assert!(method
            .validate_send_block(&mut bad_targets, &params)
            .unwrap_err()
            .is_vm_error(VmError::ForbiddenParam));

        // Community spork address rejected outside windows (height 50, 200, 400), accepted inside (100, 350).
        let db = new_mem_db();
        let mut comm_blk = AccountBlock {
            address: community_addr,
            amount: BigInt::ZERO,
            data: valid_data.clone(),
            ..Default::default()
        };
        for outside in [50u64, 200, 400] {
            let mut ctx = make_plasma_ctx(outside, Arc::clone(&params), Arc::clone(&db));
            assert!(method
                .receive_block(&mut ctx, &mut comm_blk)
                .unwrap_err()
                .is_vm_error(VmError::PermissionDenied));
        }

        let mut ctx_inside = make_plasma_ctx(350, Arc::clone(&params), Arc::clone(&db));
        let mut update_blk = AccountBlock {
            address: community_addr,
            amount: BigInt::ZERO,
            data: ABI_PLASMA.pack_method_panic(
                SET_VARIABLES_METHOD_NAME,
                &[
                    5_000_000u64.into(),
                    1_250_000u64.into(),
                    1_250_000u64.into(),
                    15u8.into(),
                    25u8.into(),
                ],
            ),
            ..Default::default()
        };
        method
            .receive_block(&mut ctx_inside, &mut update_blk)
            .unwrap();
        let saved = definition::get_plasma_variables(&*ctx_inside.storage()).unwrap();
        assert_eq!(saved.max_base_plasma_in_momentum, 5_000_000);
        assert_eq!(saved.fused_plasma_target, 1_250_000);
        assert_eq!(saved.pow_plasma_target, 1_250_000);
        assert_eq!(saved.max_price_change_percent, 15);
        assert_eq!(saved.price_change_denominator, 25);
    }
}
