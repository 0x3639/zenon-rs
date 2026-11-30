//! Spork embedded contract (`vm/embedded/implementation/spork.go`).
//!
//! 1:1 port of Go `CreateSporkMethod` and `ActivateSporkMethod`. All spork addresses, community
//! height windows, and enforcement delays are read from per-instance [`ProtocolParams`] rather
//! than process globals.

use num_bigint::Sign;
use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{
    PlasmaTable, VmError, SPORK_DESCRIPTION_MAX_LENGTH, SPORK_NAME_MAX_LENGTH,
    SPORK_NAME_MIN_LENGTH,
};
use zenon_abi::definition::{self, Spork, ABI_SPORK};
use zenon_abi::GoString;
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::types::Address;
use zenon_nom::AccountBlock;

use crate::embedded::EmbeddedMethod;
use crate::error::{VmExecError, VmResult};
use crate::vm_context::AccountVmContext;

#[inline]
fn is_spork_sender_allowed(addr: Address, params: &ProtocolParams) -> bool {
    params.spork_address == Some(addr) || addr == params.community_spork_address
}

fn check_spork_meta_data_static(name: &GoString, description: &GoString) -> VmResult<()> {
    if name.len() < SPORK_NAME_MIN_LENGTH || name.len() > SPORK_NAME_MAX_LENGTH {
        return Err(VmError::ForbiddenParam.into());
    }
    if description.len() > SPORK_DESCRIPTION_MAX_LENGTH {
        return Err(VmError::ForbiddenParam.into());
    }
    Ok(())
}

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

/// `CreateSpork` embedded method (`implementation.CreateSporkMethod`).
#[derive(Debug, Clone, Copy)]
pub struct CreateSporkMethod {
    pub method_name: &'static str,
}

impl CreateSporkMethod {
    fn unpack(&self, data: &[u8]) -> VmResult<(GoString, GoString)> {
        let mut vals = ABI_SPORK
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::ForbiddenParam)?
            .into_iter();
        let name = vals
            .next()
            .ok_or(VmError::ForbiddenParam)?
            .into_go_string()
            .map_err(|_| VmError::ForbiddenParam)?;
        let description = vals
            .next()
            .ok_or(VmError::ForbiddenParam)?
            .into_go_string()
            .map_err(|_| VmError::ForbiddenParam)?;
        Ok((name, description))
    }
}

impl EmbeddedMethod for CreateSporkMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        params: &ProtocolParams,
    ) -> VmResult<()> {
        if !is_spork_sender_allowed(block.address, params) {
            return Err(VmError::PermissionDenied.into());
        }
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let (name, description) = self.unpack(&block.data)?;

        // Repack for consistency (Go returns ErrForbiddenParam on pack failure).
        block.data = ABI_SPORK
            .pack_method(
                self.method_name,
                &[AbiValue::from(&name), AbiValue::from(&description)],
            )
            .map_err(|_| VmError::ForbiddenParam)?;

        check_spork_meta_data_static(&name, &description)?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        if let Err(err) = self.validate_send_block(send_block, context.params()) {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "spork",
                address = %send_block.address,
                reason = %err,
                "invalid create - syntactic validation failed"
            );
            return Err(err);
        }

        if send_block.address == context.params().community_spork_address {
            check_community_spork_address_validity(context)?;
        }

        let (name, description) = self.unpack(&send_block.data)?;
        check_spork_meta_data_static(&name, &description)?;

        let spork = Spork {
            id: send_block.hash,
            name,
            description,
            activated: false,
            enforcement_height: 0,
        };
        spork.save(&*context.storage());

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "spork",
            spork = ?spork,
            "created"
        );
        Ok(Vec::new())
    }
}

/// `ActivateSpork` embedded method (`implementation.ActivateSporkMethod`).
#[derive(Debug, Clone, Copy)]
pub struct ActivateSporkMethod {
    pub method_name: &'static str,
}

impl ActivateSporkMethod {
    fn unpack(&self, data: &[u8], err_kind: VmError) -> VmResult<zenon_common::types::Hash> {
        let mut vals = ABI_SPORK
            .unpack_method(self.method_name, data)
            .map_err(|_| err_kind)?
            .into_iter();
        let id = vals
            .next()
            .ok_or(err_kind)?
            .into_hash()
            .map_err(|_| err_kind)?;
        Ok(id)
    }
}

impl EmbeddedMethod for ActivateSporkMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        params: &ProtocolParams,
    ) -> VmResult<()> {
        if !is_spork_sender_allowed(block.address, params) {
            return Err(VmError::PermissionDenied.into());
        }
        let id = self.unpack(&block.data, VmError::UnpackError)?;
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_SPORK.pack_method(self.method_name, &[id.into()])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        if let Err(err) = self.validate_send_block(send_block, context.params()) {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "spork",
                address = %send_block.address,
                reason = %err,
                "invalid spork activation - syntactic validation failed"
            );
            return Err(err);
        }

        if send_block.address == context.params().community_spork_address {
            check_community_spork_address_validity(context)?;
        }

        let id = self.unpack(&send_block.data, VmError::ForbiddenParam)?;

        let storage = context.storage();
        let Some(mut spork) = definition::get_spork_info_by_id(&*storage, id) else {
            return Err(VmError::DataNonExistent.into());
        };
        if spork.activated {
            return Err(VmError::AlreadyActivated.into());
        }

        spork.activated = true;
        let frontier_momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        spork.enforcement_height = frontier_momentum
            .height
            .saturating_add(context.params().spork_min_height_delay);
        spork.save(&*storage);

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "spork",
            spork = ?spork,
            "activated"
        );
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use num_bigint::BigInt;
    use zenon_abi::constants::ALPHANET_PLASMA_TABLE;
    use zenon_abi::definition::{SPORK_ACTIVATE_METHOD_NAME, SPORK_CREATE_METHOD_NAME};
    use zenon_chain::store::Account;
    use zenon_common::types::{Hash, COMMUNITY_SPORK_ADDRESS, SPORK_CONTRACT};

    use super::*;
    use crate::embedded::implementation::group_a::test_support::make_test_context;

    #[test]
    fn create_and_activate_spork_by_spork_address() {
        let admin = Address::parse_panic("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt");
        let other = Address::parse_panic("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv");
        let params = Arc::new(ProtocolParams::alphanet().with_spork_address(Some(admin)));

        let create = CreateSporkMethod {
            method_name: SPORK_CREATE_METHOD_NAME,
        };
        let activate = ActivateSporkMethod {
            method_name: SPORK_ACTIVATE_METHOD_NAME,
        };
        assert_eq!(
            create.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_simple
        );
        assert_eq!(
            activate.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_simple
        );

        let mut ctx = make_test_context(SPORK_CONTRACT, 100, 1000, Arc::clone(&params));

        // Unauthorized sender fails at ValidateSendBlock.
        let mut unauth = AccountBlock {
            address: other,
            to_address: SPORK_CONTRACT,
            data: ABI_SPORK
                .pack_method(
                    SPORK_CREATE_METHOD_NAME,
                    &[
                        AbiValue::from("valid-spork"),
                        AbiValue::from("valid description"),
                    ],
                )
                .unwrap(),
            ..Default::default()
        };
        assert!(create
            .validate_send_block(&mut unauth, &params)
            .unwrap_err()
            .is_vm_error(VmError::PermissionDenied));

        // Non-zero amount fails with InvalidTokenOrAmount.
        let mut nonzero = AccountBlock {
            address: admin,
            to_address: SPORK_CONTRACT,
            amount: BigInt::from(1),
            data: unauth.data.clone(),
            ..Default::default()
        };
        assert!(create
            .validate_send_block(&mut nonzero, &params)
            .unwrap_err()
            .is_vm_error(VmError::InvalidTokenOrAmount));

        // Bad data fails CreateSpork with ForbiddenParam (not UnpackError).
        let mut bad_data = AccountBlock {
            address: admin,
            to_address: SPORK_CONTRACT,
            data: vec![1, 2, 3],
            ..Default::default()
        };
        assert!(create
            .validate_send_block(&mut bad_data, &params)
            .unwrap_err()
            .is_vm_error(VmError::ForbiddenParam));

        // Name too short (<5) fails with ForbiddenParam.
        let mut short_name = AccountBlock {
            address: admin,
            to_address: SPORK_CONTRACT,
            data: ABI_SPORK
                .pack_method(
                    SPORK_CREATE_METHOD_NAME,
                    &[AbiValue::from("abcd"), AbiValue::from("desc")],
                )
                .unwrap(),
            ..Default::default()
        };
        assert!(create
            .validate_send_block(&mut short_name, &params)
            .unwrap_err()
            .is_vm_error(VmError::ForbiddenParam));

        // Valid create saves inactive spork keyed by send_block.hash.
        let spork_id = Hash::new(b"test-spork-hash");
        let mut create_block = AccountBlock {
            address: admin,
            to_address: SPORK_CONTRACT,
            hash: spork_id,
            data: ABI_SPORK
                .pack_method(
                    SPORK_CREATE_METHOD_NAME,
                    &[
                        AbiValue::from("my-spork"),
                        AbiValue::from("description text"),
                    ],
                )
                .unwrap(),
            ..Default::default()
        };
        let descendants = create.receive_block(&mut ctx, &mut create_block).unwrap();
        assert!(descendants.is_empty());

        let stored = definition::get_spork_info_by_id(&*ctx.storage(), spork_id).unwrap();
        assert_eq!(stored.id, spork_id);
        assert_eq!(stored.name, "my-spork");
        assert_eq!(stored.description, "description text");
        assert!(!stored.activated);
        assert_eq!(stored.enforcement_height, 0);

        // Activate nonexistent spork fails with DataNonExistent.
        let mut missing_activate = AccountBlock {
            address: admin,
            to_address: SPORK_CONTRACT,
            data: ABI_SPORK
                .pack_method(SPORK_ACTIVATE_METHOD_NAME, &[Hash::new(b"nope").into()])
                .unwrap(),
            ..Default::default()
        };
        assert!(activate
            .receive_block(&mut ctx, &mut missing_activate)
            .unwrap_err()
            .is_vm_error(VmError::DataNonExistent));

        // Activate existing spork sets enforcement_height = frontier + spork_min_height_delay.
        let mut act_block = AccountBlock {
            address: admin,
            to_address: SPORK_CONTRACT,
            data: ABI_SPORK
                .pack_method(SPORK_ACTIVATE_METHOD_NAME, &[spork_id.into()])
                .unwrap(),
            ..Default::default()
        };
        activate.receive_block(&mut ctx, &mut act_block).unwrap();
        let activated = definition::get_spork_info_by_id(&*ctx.storage(), spork_id).unwrap();
        assert!(activated.activated);
        assert_eq!(
            activated.enforcement_height,
            100 + params.spork_min_height_delay
        );

        // Activating again fails with AlreadyActivated.
        assert!(activate
            .receive_block(&mut ctx, &mut act_block)
            .unwrap_err()
            .is_vm_error(VmError::AlreadyActivated));
    }

    #[test]
    fn community_spork_address_respects_windows() {
        let params = Arc::new(
            ProtocolParams::alphanet()
                .with_community_spork_window(10, 20)
                .with_community_spork_renewal_window(30, 40),
        );
        let create = CreateSporkMethod {
            method_name: SPORK_CREATE_METHOD_NAME,
        };
        let make_block = |id_seed: &[u8]| AccountBlock {
            address: COMMUNITY_SPORK_ADDRESS,
            to_address: SPORK_CONTRACT,
            hash: Hash::new(id_seed),
            data: ABI_SPORK
                .pack_method(
                    SPORK_CREATE_METHOD_NAME,
                    &[AbiValue::from("comm-spork"), AbiValue::from("desc")],
                )
                .unwrap(),
            ..Default::default()
        };

        // Outside both windows -> PermissionDenied at ReceiveBlock (ValidateSendBlock passes).
        for h in [9u64, 20, 29, 40] {
            let mut ctx = make_test_context(SPORK_CONTRACT, h, 1000, Arc::clone(&params));
            let mut blk = make_block(&h.to_be_bytes());
            assert!(create.validate_send_block(&mut blk, &params).is_ok());
            assert!(create
                .receive_block(&mut ctx, &mut blk)
                .unwrap_err()
                .is_vm_error(VmError::PermissionDenied));
        }

        // Inside either window -> succeeds.
        for h in [10u64, 19, 30, 39] {
            let mut ctx = make_test_context(SPORK_CONTRACT, h, 1000, Arc::clone(&params));
            let mut blk = make_block(&h.to_be_bytes());
            create.receive_block(&mut ctx, &mut blk).unwrap();
            assert!(definition::get_spork_info_by_id(&*ctx.storage(), blk.hash).is_some());
        }
    }
}
