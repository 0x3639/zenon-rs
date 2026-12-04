//! Plasma embedded-contract implementation (`Fuse`, `CancelFuse`, `SetVariables`).
//!
//! 1:1 port of Go `vm/embedded/implementation/plasma.go`, including Bend fault-injection hooks
//! `fusion-cancel-keeps-entry` and `plasma-cancel-keeps-fused` strictly gated behind
//! `#[cfg(feature = "bend-faults")]`.

use zenon_abi::constants::{PlasmaTable, VmError, COST_PER_FUSION_UNIT, FUSE_MIN_AMOUNT};
use zenon_abi::definition::{
    self, DefinitionError, FusionInfo, PlasmaVariables, ABI_PLASMA,
    FUSED_PLASMA_TARGET_LOWER_LIMIT, MAX_BASE_PLASMA_IN_MOMENTUM_LOWER_LIMIT,
    MAX_BASE_PLASMA_IN_MOMENTUM_UPPER_LIMIT, MAX_PRICE_CHANGE_PERCENT_LOWER_LIMIT,
    MAX_PRICE_CHANGE_PERCENT_UPPER_LIMIT, POW_PLASMA_TARGET_LOWER_LIMIT,
    PRICE_CHANGE_DENOMINATOR_LOWER_LIMIT, PRICE_CHANGE_DENOMINATOR_UPPER_LIMIT,
};
use zenon_common::logs::targets;
use zenon_common::math::WireInt;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash, PLASMA_CONTRACT, QSR_TOKEN_STANDARD};
use zenon_common::zdebug;
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::bend_faults;
use crate::embedded::implementation::group_b::wire_int_to_i512;
use crate::embedded::{CalldataCheck, EmbeddedMethod};
use crate::error::{ExecError, ExecResult};
use crate::vm_context::EmbeddedVmCtx;

fn check_community_spork_address_validity(ctx: &EmbeddedVmCtx<'_>) -> ExecResult<()> {
    let frontier_momentum = ctx
        .get_frontier_momentum()?
        .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
    let height = frontier_momentum.identifier().height;
    if definition::is_community_spork_height_authorized(height, ctx.params()) {
        Ok(())
    } else {
        Err(VmError::PermissionDenied.into())
    }
}

/// Returns `true` iff `amount` (assumed non-negative) is an exact multiple of `divisor`.
fn is_wire_multiple_of(amount: &WireInt, divisor: u64) -> bool {
    match amount {
        WireInt::Inline { mag, .. } => mag.div_rem_u64(divisor).1 == 0,
        WireInt::Oversized { mag_be, .. } => {
            let d = u128::from(divisor);
            let mut rem = 0u128;
            for &b in mag_be.iter() {
                rem = ((rem << 8) | u128::from(b)) % d;
            }
            rem == 0
        }
    }
}

/// `Fuse` embedded method (`implementation.FuseMethod`): locks sent QSR to generate plasma for a
/// beneficiary address until the entry expires and is cancelled via `CancelFuse`.
#[derive(Debug, Clone, Copy)]
pub struct FuseMethod {
    pub method_name: &'static str,
}

impl FuseMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<Address> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let beneficiary = self.unpack(&block.data)?;

        // Make sure users send QSR and at least FuseMinAmount.
        if block.token_standard != QSR_TOKEN_STANDARD
            || block.amount < WireInt::from_u256(FUSE_MIN_AMOUNT)
        {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        // Make sure users send a whole multiple of CostPerFusionUnit.
        if !is_wire_multiple_of(&block.amount, COST_PER_FUSION_UNIT) {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_PLASMA
            .pack_method(self.method_name, &[beneficiary.into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;

        let beneficiary = self
            .unpack(&send_block.data)
            .map_err(|err| ExecError::vm_panic(err.to_string()))?;
        let momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;

        let amount = wire_int_to_i512(&send_block.amount)?;
        let fusion_info = FusionInfo {
            owner: send_block.address,
            id: send_block.hash,
            amount,
            beneficiary,
            expiration_height: momentum.height.saturating_add(ctx.params().fuse_expiration),
        };
        fusion_info
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        let mut fused = definition::get_fused_amount(&ctx.storage(), beneficiary)
            .map_err(ExecError::from_dwe_def)?;
        fused.amount = fused
            .amount
            .checked_add(amount)
            .ok_or_else(|| ExecError::vm_panic("fused amount overflow"))?;
        fused
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        zdebug!(target: targets::EMBEDDED, &format!("fused new entry: contract=plasma id={} owner={} beneficiary={} amount={} total_fused={} expiration_height={}", fusion_info.id, fusion_info.owner, fused.beneficiary, fusion_info.amount, fused.amount, fusion_info.expiration_height));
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
    fn unpack(&self, data: &[u8]) -> ExecResult<Hash> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let id = self.unpack(&block.data)?;

        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_PLASMA
            .pack_method(self.method_name, &[id.into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;

        let id = self
            .unpack(&send_block.data)
            .map_err(|err| ExecError::vm_panic(err.to_string()))?;
        let momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;

        let fusion_info = match definition::get_fusion_info(&ctx.storage(), send_block.address, id)
        {
            Ok(info) => info,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => return Err(ExecError::from_dwe_def(err)),
        };

        if fusion_info.expiration_height > momentum.height {
            return Err(VmError::RevokeNotDue.into());
        }

        let mut fused = definition::get_fused_amount(&ctx.storage(), fusion_info.beneficiary)
            .map_err(ExecError::from_dwe_def)?;
        if !bend_faults::is_fault_armed(bend_faults::PLASMA_CANCEL_KEEPS_FUSED) {
            fused.amount = fused
                .amount
                .checked_sub(fusion_info.amount)
                .ok_or_else(|| ExecError::vm_panic("fused amount underflow"))?;

            zdebug!(target: targets::EMBEDDED, &format!("canceled fusion entry: contract=plasma id={} beneficiary={} remaining={}", fusion_info.id, fused.beneficiary, fused.amount));

            if fused.amount.is_zero() {
                fused
                    .delete(&mut ctx.storage_mut())
                    .map_err(ExecError::from_dwe_def)?;
            } else {
                fused
                    .save(&mut ctx.storage_mut())
                    .map_err(ExecError::from_dwe_def)?;
            }
        }

        if !bend_faults::is_fault_armed(bend_faults::FUSION_CANCEL_KEEPS_ENTRY) {
            fusion_info
                .delete(&mut ctx.storage_mut())
                .map_err(ExecError::from_dwe_def)?;
        }

        Ok(vec![AccountBlock {
            address: PLASMA_CONTRACT,
            to_address: send_block.address,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: WireInt::from_i512(fusion_info.amount),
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
    fn unpack(&self, data: &[u8]) -> ExecResult<PlasmaVariables> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let is_spork = params.spork_address == Some(block.address);
        let is_community = block.address == params.community_spork_address;
        if !is_spork && !is_community {
            return Err(VmError::PermissionDenied.into());
        }

        let param = self.unpack(&block.data)?;

        if !block.amount.is_zero() {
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

        let packed = ABI_PLASMA
            .pack_method(
                self.method_name,
                &[
                    param.max_base_plasma_in_momentum.into(),
                    param.fused_plasma_target.into(),
                    param.pow_plasma_target.into(),
                    param.max_price_change_percent.into(),
                    param.price_change_denominator.into(),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        if send_block.address == ctx.params().community_spork_address {
            check_community_spork_address_validity(ctx)?;
        }

        let param = self.unpack(&send_block.data)?;
        let mut variables =
            definition::get_plasma_variables_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_dwe_def)?;

        variables.max_base_plasma_in_momentum = param.max_base_plasma_in_momentum;
        variables.fused_plasma_target = param.fused_plasma_target;
        variables.pow_plasma_target = param.pow_plasma_target;
        variables.max_price_change_percent = param.max_price_change_percent;
        variables.price_change_denominator = param.price_change_denominator;
        variables
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        zdebug!(target: targets::EMBEDDED, &format!("plasma variables updated: contract=plasma variables={:?}", variables));
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zenon_abi::constants::{ALPHANET_PLASMA_TABLE, DECIMALS};
    use zenon_abi::definition::{
        CANCEL_FUSE_METHOD_NAME, FUSE_METHOD_NAME, SET_VARIABLES_METHOD_NAME,
    };
    use zenon_common::math::I512;
    use zenon_common::types::ZNN_TOKEN_STANDARD;

    use crate::embedded::implementation::group_b::test_helpers::GroupBTestHarness;
    use crate::embedded::SporkFlags;

    use super::*;

    fn make_plasma_harness(height: u64, params: Arc<ProtocolParams>) -> GroupBTestHarness {
        GroupBTestHarness::with_all(
            PLASMA_CONTRACT,
            1,
            height,
            1000,
            SporkFlags::default(),
            params,
            false,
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

        // Validation rejects wrong token, below minimum, and non-multiple of CostPerFusionUnit.
        let mut bad = AccountBlock {
            address: owner,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from_u64((10 * DECIMALS) as u64),
            data: ABI_PLASMA.pack_method_panic(FUSE_METHOD_NAME, &[beneficiary.into()]),
            ..Default::default()
        };
        assert!(fuse
            .validate_send_block(&bad, &params)
            .unwrap_err()
            .is_vm_error(VmError::InvalidTokenOrAmount));

        bad.token_standard = QSR_TOKEN_STANDARD;
        bad.amount = WireInt::from_u64((9 * DECIMALS) as u64);
        assert!(fuse
            .validate_send_block(&bad, &params)
            .unwrap_err()
            .is_vm_error(VmError::InvalidTokenOrAmount));

        bad.amount = WireInt::from_u64((10 * DECIMALS + 1) as u64);
        assert!(fuse
            .validate_send_block(&bad, &params)
            .unwrap_err()
            .is_vm_error(VmError::InvalidTokenOrAmount));

        // Valid fuse at height 5 -> expires at 5 + 10 = 15.
        let mut h = make_plasma_harness(5, Arc::clone(&params));
        let fuse_id = Hash::new(b"fuse-1");
        let fuse_send = AccountBlock {
            address: owner,
            hash: fuse_id,
            token_standard: QSR_TOKEN_STANDARD,
            amount: WireInt::from_u64((50 * DECIMALS) as u64),
            data: ABI_PLASMA.pack_method_panic(FUSE_METHOD_NAME, &[beneficiary.into()]),
            ..Default::default()
        };
        let blocks = fuse.receive_block(&mut h.ctx, &fuse_send).unwrap();
        assert!(blocks.is_empty());

        let stored = definition::get_fusion_info(&h.ctx.storage(), owner, fuse_id).unwrap();
        assert_eq!(stored.expiration_height, 15);
        assert_eq!(stored.beneficiary, beneficiary);
        assert_eq!(
            definition::get_fused_amount(&h.ctx.storage(), beneficiary)
                .unwrap()
                .amount,
            I512::from_u64((50 * DECIMALS) as u64)
        );

        // Cancel by non-owner fails with DataNonExistent.
        h.set_height(14);
        let other_cancel = AccountBlock {
            address: beneficiary,
            amount: WireInt::ZERO,
            data: ABI_PLASMA.pack_method_panic(CANCEL_FUSE_METHOD_NAME, &[fuse_id.into()]),
            ..Default::default()
        };
        assert!(cancel
            .receive_block(&mut h.ctx, &other_cancel)
            .unwrap_err()
            .is_vm_error(VmError::DataNonExistent));

        // Cancel at height 14 fails with RevokeNotDue.
        let owner_cancel = AccountBlock {
            address: owner,
            amount: WireInt::ZERO,
            data: ABI_PLASMA.pack_method_panic(CANCEL_FUSE_METHOD_NAME, &[fuse_id.into()]),
            ..Default::default()
        };
        assert!(cancel
            .receive_block(&mut h.ctx, &owner_cancel)
            .unwrap_err()
            .is_vm_error(VmError::RevokeNotDue));

        // Cancel at height 15 succeeds, deletes entry and fused amount, refunds QSR.
        h.set_height(15);
        let refund_blocks = cancel.receive_block(&mut h.ctx, &owner_cancel).unwrap();
        assert_eq!(refund_blocks.len(), 1);
        assert_eq!(refund_blocks[0].to_address, owner);
        assert_eq!(refund_blocks[0].token_standard, QSR_TOKEN_STANDARD);
        assert_eq!(
            refund_blocks[0].amount,
            WireInt::from_u64((50 * DECIMALS) as u64)
        );
        assert!(matches!(
            definition::get_fusion_info(&h.ctx.storage(), owner, fuse_id),
            Err(DefinitionError::Vm(VmError::DataNonExistent))
        ));
        assert_eq!(
            definition::get_fused_amount(&h.ctx.storage(), beneficiary)
                .unwrap()
                .amount,
            I512::ZERO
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
        let blk = AccountBlock {
            address: random_addr,
            amount: WireInt::ZERO,
            data: valid_data.clone(),
            ..Default::default()
        };
        assert!(method
            .validate_send_block(&blk, &params)
            .unwrap_err()
            .is_vm_error(VmError::PermissionDenied));

        // Targets exceeding ceiling rejected with ForbiddenParam.
        let bad_targets = AccountBlock {
            address: spork_addr,
            amount: WireInt::ZERO,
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
            .validate_send_block(&bad_targets, &params)
            .unwrap_err()
            .is_vm_error(VmError::ForbiddenParam));

        // Community spork address rejected outside windows (height 50, 200, 400), accepted inside (100, 350).
        let comm_blk = AccountBlock {
            address: community_addr,
            amount: WireInt::ZERO,
            data: valid_data,
            ..Default::default()
        };
        let mut h = make_plasma_harness(50, Arc::clone(&params));
        for outside in [50u64, 200, 400] {
            h.set_height(outside);
            assert!(method
                .receive_block(&mut h.ctx, &comm_blk)
                .unwrap_err()
                .is_vm_error(VmError::PermissionDenied));
        }

        h.set_height(350);
        let update_blk = AccountBlock {
            address: community_addr,
            amount: WireInt::ZERO,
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
        method.receive_block(&mut h.ctx, &update_blk).unwrap();
        let saved = definition::get_plasma_variables(&h.ctx.storage()).unwrap();
        assert_eq!(saved.max_base_plasma_in_momentum, 5_000_000);
        assert_eq!(saved.fused_plasma_target, 1_250_000);
        assert_eq!(saved.pow_plasma_target, 1_250_000);
        assert_eq!(saved.max_price_change_percent, 15);
        assert_eq!(saved.price_change_denominator, 25);
    }
}
