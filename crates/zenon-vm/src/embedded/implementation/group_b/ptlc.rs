//! PTLC embedded-contract implementation (`Create`, `Reclaim`, `Unlock`, `ProxyUnlock`,
//! `CreateWithReclaimLock`, `ReclaimWithSignature`).
//!
//! 1:1 port of Go `vm/embedded/implementation/ptlc.go` plus all unit tests from `ptlc_test.go`,
//! `ptlc_point_test.go`, `ptlc_hardening_test.go`, and `ptlc_reclaim_test.go`.
//!
//! Includes Bend fault-injection hook `ptlc-unlock-keeps-entry` strictly gated behind
//! `#[cfg(feature = "bend-faults")]`.

use k256::schnorr::Signature as SchnorrSignature;
use num_bigint::{BigInt, Sign};
use zenon_abi::constants::{PlasmaTable, VmError};
use zenon_abi::definition::{
    self, CreatePtlcParam, CreateWithReclaimLockPtlcParam, DefinitionError, ProxyUnlockPtlcParam,
    PtlcInfo, PtlcReclaimLock, ReclaimWithSignaturePtlcParam, UnlockPtlcParam, ABI_PTLC,
    POINT_TYPE_BIP340, POINT_TYPE_ED25519, POINT_TYPE_SECP256K1_POINT, PTLC_RECLAIM_SIGNATURE_SIZE,
};
use zenon_common::crypto::{
    bip340_parse_pubkey, check_ed25519_point_lock, encode_base64_std, hash_bytes,
    secp256k1_decompress_pubkey, secp256k1_verify_point_scalar,
};
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{Address, Hash, PTLC_CONTRACT, USER_ADDR_BYTE};
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};
use zenon_wallet::verify_signature;

use crate::bend_faults;
use crate::embedded::EmbeddedMethod;
use crate::error::{VmExecError, VmResult};
use crate::vm_context::AccountVmContext;

const COMPRESSED_POINT_EVEN: u8 = 0x02;
const COMPRESSED_POINT_ODD: u8 = 0x03;

/// secp256k1 field prime `p = 2^256 - 2^32 - 977` (big-endian).
const SECP256K1_FIELD_PRIME: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xff, 0xff, 0xfc, 0x2f,
];

/// secp256k1 group order `n` (big-endian).
const SECP256K1_GROUP_ORDER: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe,
    0xba, 0xae, 0xdc, 0xe6, 0xaf, 0x48, 0xa0, 0x3b, 0xbf, 0xd2, 0x5e, 0x8c, 0xd0, 0x36, 0x41, 0x41,
];

fn is_positive_amount(amount: &BigInt) -> bool {
    amount.sign() == Sign::Plus
}

fn is_zero_amount(amount: &BigInt) -> bool {
    amount.sign() == Sign::NoSign
}

fn signature_hash_for_log(signature: &[u8]) -> String {
    encode_base64_std(&hash_bytes(signature))
}

fn is_payable_destination(address: Address) -> bool {
    address.0[0] == USER_ADDR_BYTE && !address.is_zero()
}

fn is_ptlc_witness_size(size: usize) -> bool {
    matches!(
        size,
        x if Some(x) == definition::point_type_witness_size(POINT_TYPE_ED25519).map(usize::from)
            || Some(x) == definition::point_type_witness_size(POINT_TYPE_BIP340).map(usize::from)
            || Some(x)
                == definition::point_type_witness_size(POINT_TYPE_SECP256K1_POINT)
                    .map(usize::from)
    )
}

/// Validates a 32-byte Ed25519 PTLC point-lock matching `filippo.io/edwards25519@v1.1.0`
/// `Point.SetBytes` + `MultByCofactor != identity` (`implementation.checkED25519PointLock`).
fn check_ed25519_point_lock_vm(point_lock: &[u8]) -> VmResult<()> {
    check_ed25519_point_lock(point_lock).map_err(|_| VmError::InvalidPointLock.into())
}

/// Verifies a BIP-340 Schnorr signature over a raw 32-byte digest with exact `btcec/v2/schnorr`
/// error precedence: parse signature (`len == 64`, `r < p`, `s < n`) -> parse pubkey -> `verify_raw`
/// (`implementation.verifyBIP340Signature`).
pub(crate) fn verify_bip340_signature(
    message: &[u8],
    point_lock: &[u8],
    signature: &[u8],
) -> VmResult<()> {
    if signature.len() != 64
        || signature[..32] >= SECP256K1_FIELD_PRIME[..]
        || signature[32..64] >= SECP256K1_GROUP_ORDER[..]
    {
        return Err(VmError::InvalidPointSignature.into());
    }
    let vk = bip340_parse_pubkey(point_lock).map_err(|_| VmError::InvalidPointLock)?;
    let sig = SchnorrSignature::try_from(signature).map_err(|_| VmError::InvalidPointSignature)?;
    if message.len() != 32 {
        return Err(VmError::InvalidPointSignature.into());
    }
    vk.verify_raw(message, &sig)
        .map_err(|_| VmError::InvalidPointSignature.into())
}

pub(crate) fn verify_point_scalar(point_lock: &[u8], scalar: &[u8]) -> VmResult<()> {
    let expected =
        definition::point_type_witness_size(POINT_TYPE_SECP256K1_POINT).unwrap() as usize;
    if scalar.len() != expected {
        return Err(VmError::InvalidPointScalar.into());
    }
    secp256k1_verify_point_scalar(point_lock, scalar)
        .map_err(|_| VmError::InvalidPointScalar.into())
}

pub(crate) fn check_point_lock(point_type: u8, point_lock: &[u8]) -> VmResult<()> {
    let Some(size) = definition::point_type_pub_key_size(point_type) else {
        return Err(VmError::InvalidPointType.into());
    };
    if point_lock.len() != size as usize {
        return Err(VmError::InvalidPointLock.into());
    }

    match point_type {
        POINT_TYPE_ED25519 => check_ed25519_point_lock_vm(point_lock)?,
        POINT_TYPE_BIP340 => {
            bip340_parse_pubkey(point_lock).map_err(|_| VmError::InvalidPointLock)?;
        }
        POINT_TYPE_SECP256K1_POINT => {
            if point_lock[0] != COMPRESSED_POINT_EVEN && point_lock[0] != COMPRESSED_POINT_ODD {
                return Err(VmError::InvalidPointLock.into());
            }
            secp256k1_decompress_pubkey(point_lock).map_err(|_| VmError::InvalidPointLock)?;
        }
        _ => return Err(VmError::InvalidPointType.into()),
    }
    Ok(())
}

pub(crate) fn check_ptlc(param: &CreatePtlcParam) -> VmResult<()> {
    check_point_lock(param.point_type, &param.point_lock)?;

    if param.point_type == POINT_TYPE_SECP256K1_POINT && param.destination.is_zero() {
        return Err(VmError::InvalidDestination.into());
    }
    if !param.destination.is_zero() && !is_payable_destination(param.destination) {
        return Err(VmError::InvalidDestination.into());
    }

    Ok(())
}

fn check_reclaimable_ptlc_info(ptlc_info: &PtlcInfo) -> VmResult<()> {
    if ptlc_info.amount.sign() != Sign::Plus {
        return Err(VmError::InvalidTokenOrAmount.into());
    }
    if ptlc_info.expiration_time <= 0 {
        return Err(VmError::InvalidExpirationTime.into());
    }
    Ok(())
}

pub(crate) fn check_stored_ptlc_info(ptlc_info: &PtlcInfo) -> VmResult<()> {
    check_reclaimable_ptlc_info(ptlc_info)?;
    check_ptlc(&CreatePtlcParam {
        expiration_time: ptlc_info.expiration_time,
        point_type: ptlc_info.point_type,
        point_lock: ptlc_info.point_lock.clone(),
        destination: ptlc_info.destination,
    })
}

pub(crate) fn verify_ptlc_witness(
    ptlc_info: &PtlcInfo,
    chain_identifier: u64,
    id: Hash,
    destination: Address,
    witness: &[u8],
) -> VmResult<()> {
    let Some(witness_size) = definition::point_type_witness_size(ptlc_info.point_type) else {
        return Err(VmError::InvalidPointType.into());
    };

    if witness.len() != witness_size as usize {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "ptlc",
            id = %ptlc_info.id,
            received_size = witness.len(),
            expected_size = witness_size,
            "invalid unlock - witness is wrong size"
        );
        if ptlc_info.point_type == POINT_TYPE_SECP256K1_POINT {
            return Err(VmError::InvalidPointScalar.into());
        }
        return Err(VmError::InvalidPointSignature.into());
    }

    match ptlc_info.point_type {
        POINT_TYPE_ED25519 | POINT_TYPE_BIP340 => {
            let unlock_message = definition::get_ptlc_unlock_message(
                chain_identifier,
                ptlc_info.point_type,
                id,
                destination,
            );
            verify_point_signature(
                ptlc_info.point_type,
                &ptlc_info.point_lock,
                &unlock_message,
                witness,
            )
        }
        POINT_TYPE_SECP256K1_POINT => verify_point_scalar(&ptlc_info.point_lock, witness),
        _ => Err(VmError::InvalidPointType.into()),
    }
}

fn verify_point_signature(
    point_type: u8,
    point_lock: &[u8],
    message: &[u8],
    signature: &[u8],
) -> VmResult<()> {
    match point_type {
        POINT_TYPE_ED25519 => {
            let valid = verify_signature(point_lock, message, signature)
                .map_err(|_| VmError::InvalidPointLock)?;
            if !valid {
                return Err(VmError::InvalidPointSignature.into());
            }
            Ok(())
        }
        POINT_TYPE_BIP340 => verify_bip340_signature(message, point_lock, signature),
        _ => Err(VmError::InvalidPointType.into()),
    }
}

pub(crate) fn is_reclaim_point_type(point_type: u8) -> bool {
    point_type == POINT_TYPE_ED25519 || point_type == POINT_TYPE_BIP340
}

pub(crate) fn check_reclaim_lock(point_type: u8, point_lock: &[u8]) -> VmResult<()> {
    if !is_reclaim_point_type(point_type) {
        return Err(VmError::InvalidPointType.into());
    }
    check_point_lock(point_type, point_lock)
}

pub(crate) fn verify_ptlc_reclaim_signature(
    ptlc_info: &PtlcInfo,
    reclaim_lock: &PtlcReclaimLock,
    chain_identifier: u64,
    signature: &[u8],
) -> VmResult<()> {
    check_reclaim_lock(reclaim_lock.point_type, &reclaim_lock.point_lock)?;
    let expected_size =
        definition::point_type_witness_size(reclaim_lock.point_type).unwrap_or(0) as usize;
    if signature.len() != expected_size {
        return Err(VmError::InvalidPointSignature.into());
    }
    let reclaim_message =
        definition::get_ptlc_reclaim_message(chain_identifier, reclaim_lock.point_type, ptlc_info);
    verify_point_signature(
        reclaim_lock.point_type,
        &reclaim_lock.point_lock,
        &reclaim_message,
        signature,
    )
}

fn get_ptlc_reclaim_lock(context: &dyn AccountVmContext, id: Hash) -> Option<PtlcReclaimLock> {
    match definition::get_ptlc_reclaim_lock(&*context.storage(), id) {
        Ok(lock) => Some(lock),
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => None,
        Err(err) => deal_with_err(Err(err)),
    }
}

fn delete_ptlc_reclaim_lock(context: &dyn AccountVmContext, id: Hash) {
    if let Some(reclaim_lock) = get_ptlc_reclaim_lock(context, id) {
        deal_with_err(reclaim_lock.delete(&*context.storage()));
    }
}

/// `Create` embedded method (`implementation.CreatePtlcMethod`): locks sent tokens behind a point
/// lock until `expiration_time`.
#[derive(Debug, Clone, Copy)]
pub struct CreatePtlcMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for CreatePtlcMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = CreatePtlcParam::unpack(&block.data).map_err(|_| VmError::UnpackError)?;
        check_ptlc(&param)?;

        if !is_positive_amount(&block.amount) {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "ptlc",
                address = %block.address,
                "invalid create - amount must be positive"
            );
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = param.pack()?;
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
                contract = "ptlc",
                address = %send_block.address,
                reason = %err,
                "invalid create - syntactic validation failed"
            );
            return Err(err);
        }

        let param = deal_with_err(CreatePtlcParam::unpack(&send_block.data));
        let momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let now = system_time_to_unix_secs(momentum.timestamp_time());

        if now >= param.expiration_time {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "ptlc",
                address = %send_block.address,
                time = now,
                expiration_time = param.expiration_time,
                "invalid create - cannot create already expired"
            );
            return Err(VmError::InvalidExpirationTime.into());
        }

        let ptlc_info = PtlcInfo {
            id: send_block.hash,
            time_locked: send_block.address,
            token_standard: send_block.token_standard,
            amount: send_block.amount.clone(),
            expiration_time: param.expiration_time,
            point_type: param.point_type,
            point_lock: param.point_lock,
            destination: param.destination,
        };

        deal_with_err(ptlc_info.save(&*context.storage()));
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "ptlc",
            ptlc_info = %ptlc_info,
            "created"
        );
        Ok(Vec::new())
    }
}

/// `Reclaim` embedded method (`implementation.ReclaimPtlcMethod`): creator reclaims an expired
/// PTLC entry without a reclaim lock.
#[derive(Debug, Clone, Copy)]
pub struct ReclaimPtlcMethod {
    pub method_name: &'static str,
}

impl ReclaimPtlcMethod {
    fn unpack(&self, data: &[u8]) -> VmResult<Hash> {
        let mut vals = ABI_PTLC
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

impl EmbeddedMethod for ReclaimPtlcMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let id = self.unpack(&block.data)?;

        if !is_zero_amount(&block.amount) {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_PTLC.pack_method(self.method_name, &[id.into()])?;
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
                contract = "ptlc",
                address = %send_block.address,
                reason = %err,
                "invalid reclaim - syntactic validation failed"
            );
            return Err(err);
        }

        let id = deal_with_err(self.unpack(&send_block.data));
        let storage = context.storage();
        let ptlc_info = match definition::get_ptlc_info(&*storage, id) {
            Ok(info) => info,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                tracing::debug!(
                    target: targets::EMBEDDED,
                    contract = "ptlc",
                    id = %id,
                    address = %send_block.address,
                    "invalid reclaim - entry does not exist"
                );
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err(err)),
        };

        if let Err(err) = check_reclaimable_ptlc_info(&ptlc_info) {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "ptlc",
                id = %ptlc_info.id,
                address = %send_block.address,
                reason = %err,
                "invalid reclaim - corrupt entry"
            );
            return Err(err);
        }

        if ptlc_info.time_locked != send_block.address {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "ptlc",
                id = %ptlc_info.id,
                address = %send_block.address,
                "invalid reclaim - permission denied"
            );
            return Err(VmError::PermissionDenied.into());
        }

        if get_ptlc_reclaim_lock(context, id).is_some() {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "ptlc",
                id = %ptlc_info.id,
                address = %send_block.address,
                "invalid reclaim - entry has a reclaim lock"
            );
            return Err(VmError::ReclaimSignatureRequired.into());
        }

        let momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let now = system_time_to_unix_secs(momentum.timestamp_time());

        if now < ptlc_info.expiration_time {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "ptlc",
                id = %ptlc_info.id,
                address = %send_block.address,
                time = now,
                expiration_time = ptlc_info.expiration_time,
                "invalid reclaim - entry not expired"
            );
            return Err(VmError::ReclaimNotDue.into());
        }

        deal_with_err(ptlc_info.delete(&*storage));
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "ptlc",
            ptlc_info = %ptlc_info,
            "reclaimed"
        );

        Ok(vec![AccountBlock {
            address: PTLC_CONTRACT,
            to_address: ptlc_info.time_locked,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: ptlc_info.amount,
            token_standard: ptlc_info.token_standard,
            data: Vec::new(),
            ..Default::default()
        }])
    }
}

pub(crate) fn unlock_ptlc(
    context: &dyn AccountVmContext,
    send_block: &AccountBlock,
    id: Hash,
    destination: Address,
    witness: &[u8],
) -> VmResult<Vec<AccountBlock>> {
    let storage = context.storage();
    let ptlc_info = match definition::get_ptlc_info(&*storage, id) {
        Ok(info) => info,
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "ptlc",
                id = %id,
                address = %send_block.address,
                "invalid unlock - entry does not exist"
            );
            return Err(VmError::DataNonExistent.into());
        }
        Err(err) => deal_with_err(Err(err)),
    };

    if let Err(err) = check_stored_ptlc_info(&ptlc_info) {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "ptlc",
            id = %ptlc_info.id,
            address = %send_block.address,
            reason = %err,
            "invalid unlock - corrupt entry"
        );
        return Err(err);
    }

    if !is_payable_destination(destination) {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "ptlc",
            id = %ptlc_info.id,
            address = %send_block.address,
            destination = %destination,
            "invalid unlock - destination cannot be paid"
        );
        return Err(VmError::InvalidDestination.into());
    }

    if !ptlc_info.destination.is_zero() && destination != ptlc_info.destination {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "ptlc",
            id = %ptlc_info.id,
            address = %send_block.address,
            destination = %destination,
            expected = %ptlc_info.destination,
            "invalid unlock - wrong destination"
        );
        return Err(VmError::PermissionDenied.into());
    }

    let momentum = deal_with_err(context.get_frontier_momentum())
        .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
    let now = system_time_to_unix_secs(momentum.timestamp_time());

    if now >= ptlc_info.expiration_time {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "ptlc",
            id = %ptlc_info.id,
            address = %send_block.address,
            time = now,
            expiration_time = ptlc_info.expiration_time,
            "invalid unlock - entry is expired"
        );
        return Err(VmError::Expired.into());
    }

    if let Err(err) = verify_ptlc_witness(
        &ptlc_info,
        momentum.chain_identifier,
        id,
        destination,
        witness,
    ) {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "ptlc",
            id = %ptlc_info.id,
            address = %send_block.address,
            destination = %destination,
            witness_hash = %signature_hash_for_log(witness),
            reason = %err,
            "invalid unlock - invalid witness"
        );
        return Err(err);
    }

    if !bend_faults::is_fault_armed(bend_faults::PTLC_UNLOCK_KEEPS_ENTRY) {
        deal_with_err(ptlc_info.delete(&*storage));
    }
    delete_ptlc_reclaim_lock(context, id);
    tracing::debug!(
        target: targets::EMBEDDED,
        contract = "ptlc",
        ptlc_info = %ptlc_info,
        destination = %destination,
        witness_hash = %signature_hash_for_log(witness),
        "unlocked"
    );

    Ok(vec![AccountBlock {
        address: PTLC_CONTRACT,
        to_address: destination,
        block_type: BLOCK_TYPE_CONTRACT_SEND,
        amount: ptlc_info.amount,
        token_standard: ptlc_info.token_standard,
        data: Vec::new(),
        ..Default::default()
    }])
}

/// `Unlock` embedded method (`implementation.UnlockPtlcMethod`): caller claims an unexpired PTLC
/// entry to their own address by presenting a valid point witness.
#[derive(Debug, Clone, Copy)]
pub struct UnlockPtlcMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UnlockPtlcMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = UnlockPtlcParam::unpack(&block.data).map_err(|_| VmError::UnpackError)?;

        if !is_zero_amount(&block.amount) {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        if !is_ptlc_witness_size(param.signature.len()) {
            return Err(VmError::InvalidPointSignature.into());
        }

        block.data = param.pack()?;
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
                contract = "ptlc",
                address = %send_block.address,
                reason = %err,
                "invalid unlock - syntactic validation failed"
            );
            return Err(err);
        }

        let param = deal_with_err(UnlockPtlcParam::unpack(&send_block.data));
        unlock_ptlc(
            context,
            send_block,
            param.id,
            send_block.address,
            &param.signature,
        )
    }
}

/// `ProxyUnlock` embedded method (`implementation.ProxyUnlockPtlcMethod`): anyone claims an
/// unexpired PTLC entry on behalf of a payable destination address.
#[derive(Debug, Clone, Copy)]
pub struct ProxyUnlockPtlcMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for ProxyUnlockPtlcMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = ProxyUnlockPtlcParam::unpack(&block.data).map_err(|_| VmError::UnpackError)?;

        if !is_zero_amount(&block.amount) {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        if !is_payable_destination(param.destination) {
            return Err(VmError::InvalidDestination.into());
        }

        if !is_ptlc_witness_size(param.signature.len()) {
            return Err(VmError::InvalidPointSignature.into());
        }

        block.data = param.pack()?;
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
                contract = "ptlc",
                address = %send_block.address,
                reason = %err,
                "invalid unlock - syntactic validation failed"
            );
            return Err(err);
        }

        let param = deal_with_err(ProxyUnlockPtlcParam::unpack(&send_block.data));
        unlock_ptlc(
            context,
            send_block,
            param.id,
            param.destination,
            &param.signature,
        )
    }
}

/// `CreateWithReclaimLock` embedded method (`implementation.CreateWithReclaimLockPtlcMethod`):
/// creates a PTLC entry paired with a signature reclaim lock.
#[derive(Debug, Clone, Copy)]
pub struct CreateWithReclaimLockPtlcMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for CreateWithReclaimLockPtlcMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = CreateWithReclaimLockPtlcParam::unpack(&block.data)
            .map_err(|_| VmError::UnpackError)?;

        check_ptlc(&CreatePtlcParam {
            expiration_time: param.expiration_time,
            point_type: param.point_type,
            point_lock: param.point_lock.clone(),
            destination: param.destination,
        })?;

        check_reclaim_lock(param.reclaim_point_type, &param.reclaim_point_lock)?;

        if !is_positive_amount(&block.amount) {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "ptlc",
                address = %block.address,
                "invalid create - amount must be positive"
            );
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = param.pack()?;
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
                contract = "ptlc",
                address = %send_block.address,
                reason = %err,
                "invalid create - syntactic validation failed"
            );
            return Err(err);
        }

        let param = deal_with_err(CreateWithReclaimLockPtlcParam::unpack(&send_block.data));
        let momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let now = system_time_to_unix_secs(momentum.timestamp_time());

        if now >= param.expiration_time {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "ptlc",
                address = %send_block.address,
                time = now,
                expiration_time = param.expiration_time,
                "invalid create - cannot create already expired"
            );
            return Err(VmError::InvalidExpirationTime.into());
        }

        let storage = context.storage();
        let ptlc_info = PtlcInfo {
            id: send_block.hash,
            time_locked: send_block.address,
            token_standard: send_block.token_standard,
            amount: send_block.amount.clone(),
            expiration_time: param.expiration_time,
            point_type: param.point_type,
            point_lock: param.point_lock,
            destination: param.destination,
        };
        let reclaim_lock = PtlcReclaimLock {
            id: send_block.hash,
            point_type: param.reclaim_point_type,
            point_lock: param.reclaim_point_lock,
        };

        deal_with_err(ptlc_info.save(&*storage));
        deal_with_err(reclaim_lock.save(&*storage));
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "ptlc",
            ptlc_info = %ptlc_info,
            reclaim_lock = %reclaim_lock,
            "created"
        );
        Ok(Vec::new())
    }
}

/// `ReclaimWithSignature` embedded method (`implementation.ReclaimWithSignaturePtlcMethod`):
/// creator reclaims an expired reclaim-locked PTLC entry by presenting a signature over the
/// entry's reclaim message.
#[derive(Debug, Clone, Copy)]
pub struct ReclaimWithSignaturePtlcMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for ReclaimWithSignaturePtlcMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param =
            ReclaimWithSignaturePtlcParam::unpack(&block.data).map_err(|_| VmError::UnpackError)?;

        if !is_zero_amount(&block.amount) {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        if param.signature.len() != PTLC_RECLAIM_SIGNATURE_SIZE {
            return Err(VmError::InvalidPointSignature.into());
        }

        block.data = param.pack()?;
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
                contract = "ptlc",
                address = %send_block.address,
                reason = %err,
                "invalid reclaim - syntactic validation failed"
            );
            return Err(err);
        }

        let param = deal_with_err(ReclaimWithSignaturePtlcParam::unpack(&send_block.data));
        let storage = context.storage();
        let ptlc_info = match definition::get_ptlc_info(&*storage, param.id) {
            Ok(info) => info,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                tracing::debug!(
                    target: targets::EMBEDDED,
                    contract = "ptlc",
                    id = %param.id,
                    address = %send_block.address,
                    "invalid reclaim - entry does not exist"
                );
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err(err)),
        };

        if let Err(err) = check_reclaimable_ptlc_info(&ptlc_info) {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "ptlc",
                id = %ptlc_info.id,
                address = %send_block.address,
                reason = %err,
                "invalid reclaim - corrupt entry"
            );
            return Err(err);
        }

        if ptlc_info.time_locked != send_block.address {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "ptlc",
                id = %ptlc_info.id,
                address = %send_block.address,
                "invalid reclaim - permission denied"
            );
            return Err(VmError::PermissionDenied.into());
        }

        let Some(reclaim_lock) = get_ptlc_reclaim_lock(context, param.id) else {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "ptlc",
                id = %ptlc_info.id,
                address = %send_block.address,
                "invalid reclaim - entry has no reclaim lock"
            );
            return Err(VmError::NoReclaimLock.into());
        };

        let momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let now = system_time_to_unix_secs(momentum.timestamp_time());

        if now < ptlc_info.expiration_time {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "ptlc",
                id = %ptlc_info.id,
                address = %send_block.address,
                time = now,
                expiration_time = ptlc_info.expiration_time,
                "invalid reclaim - entry not expired"
            );
            return Err(VmError::ReclaimNotDue.into());
        }

        if let Err(err) = verify_ptlc_reclaim_signature(
            &ptlc_info,
            &reclaim_lock,
            momentum.chain_identifier,
            &param.signature,
        ) {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "ptlc",
                id = %ptlc_info.id,
                address = %send_block.address,
                signature_hash = %signature_hash_for_log(&param.signature),
                reason = %err,
                "invalid reclaim - invalid signature"
            );
            return Err(err);
        }

        deal_with_err(ptlc_info.delete(&*storage));
        deal_with_err(reclaim_lock.delete(&*storage));
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "ptlc",
            ptlc_info = %ptlc_info,
            reclaim_lock = %reclaim_lock,
            signature_hash = %signature_hash_for_log(&param.signature),
            "reclaimed"
        );

        Ok(vec![AccountBlock {
            address: PTLC_CONTRACT,
            to_address: ptlc_info.time_locked,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: ptlc_info.amount,
            token_standard: ptlc_info.token_standard,
            data: Vec::new(),
            ..Default::default()
        }])
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;

    use k256::elliptic_curve::sec1::ToEncodedPoint;
    use k256::elliptic_curve::PrimeField;
    use k256::schnorr::SigningKey as SchnorrSigningKey;
    use k256::{ProjectivePoint, Scalar};
    use zenon_abi::constants::MAX_DATA_LENGTH;
    use zenon_abi::definition::{
        CREATE_PTLC_METHOD_NAME, CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME,
        PROXY_UNLOCK_PTLC_METHOD_NAME, PTLC_RECLAIM_MESSAGE_DOMAIN, PTLC_UNLOCK_MESSAGE_DOMAIN,
        RECLAIM_PTLC_METHOD_NAME, RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME, UNLOCK_PTLC_METHOD_NAME,
    };
    use zenon_chain::account::new_account_store;
    use zenon_chain::store::{Account, AccountMailbox, Cache, Momentum};
    use zenon_chain::ChainError;
    use zenon_common::bytes::{big_int_to_bytes, join_bytes, uint64_to_bytes};
    use zenon_common::crypto::ed25519_verify;
    use zenon_common::db::{new_mem_db, Db, Patch};
    use zenon_common::ticker::{new_ticker, Ticker};
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{
        AccountHeader, HashHeight, PillarDelegationDetail, ZenonTokenStandard, CONTRACT_ADDR_BYTE,
        HTLC_CONTRACT, PLASMA_CONTRACT, QSR_TOKEN_STANDARD, ZERO_ADDRESS, ZNN_TOKEN_STANDARD,
    };
    use zenon_consensus::{ConsensusError, EpochStats, PillarReader};
    use zenon_nom::Momentum as NomMomentum;
    use zenon_wallet::{derive_with_index, KeyPair};

    use super::*;

    const RECLAIM_TEST_CHAIN: u64 = 100;
    const RECLAIM_TEST_CREATE_TIME: i64 = 100;
    const RECLAIM_TEST_EXPIRATION: i64 = 200;

    const ED25519_GROUP_ORDER: [u8; 32] = [
        0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde,
        0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x10,
    ];

    const ED25519_SMALL_ORDER_LOCKS: [(&str, &str); 14] = [
        (
            "identity",
            "0100000000000000000000000000000000000000000000000000000000000000",
        ),
        (
            "order 2",
            "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        ),
        (
            "order 4",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ),
        (
            "order 4, negated",
            "0000000000000000000000000000000000000000000000000000000000000080",
        ),
        (
            "order 8, first",
            "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05",
        ),
        (
            "order 8, first, negated",
            "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc85",
        ),
        (
            "order 8, second",
            "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a",
        ),
        (
            "order 8, second, negated",
            "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac03fa",
        ),
        (
            "identity, sign bit set",
            "0100000000000000000000000000000000000000000000000000000000000080",
        ),
        (
            "order 2, sign bit set",
            "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
        ),
        (
            "order 4 as y = p",
            "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        ),
        (
            "order 4 as y = p, negated",
            "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
        ),
        (
            "identity as y = p + 1",
            "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        ),
        (
            "identity as y = p + 1, neg",
            "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
        ),
    ];

    fn test_seed() -> Vec<u8> {
        hex::decode("01234567890123456789012345678902").unwrap()
    }

    fn user_key(index: u32) -> KeyPair {
        derive_with_index(index, &test_seed()).unwrap()
    }

    fn addr_with_prefix(prefix: u8, tag: [u8; 4]) -> Address {
        let mut bytes = [0u8; 20];
        bytes[0] = prefix;
        bytes[1..5].copy_from_slice(&tag);
        Address(bytes)
    }

    fn unregistered_contract() -> Address {
        addr_with_prefix(CONTRACT_ADDR_BYTE, [0xde, 0xad, 0xbe, 0xef])
    }

    fn first_reserved_address() -> Address {
        addr_with_prefix(CONTRACT_ADDR_BYTE + 1, [0xde, 0xad, 0xbe, 0xef])
    }

    fn last_reserved_address() -> Address {
        addr_with_prefix(0xff, [0xde, 0xad, 0xbe, 0xef])
    }

    fn point_scalar(k: u32) -> Vec<u8> {
        let s = Scalar::from(k);
        s.to_bytes().to_vec()
    }

    fn point_of(scalar_bytes: &[u8]) -> Vec<u8> {
        let arr: [u8; 32] = scalar_bytes.try_into().unwrap();
        let s = Scalar::from_repr(k256::FieldBytes::from(arr)).unwrap();
        let p = (ProjectivePoint::GENERATOR * s).to_affine();
        p.to_encoded_point(true).as_bytes().to_vec()
    }

    fn off_curve_x() -> Vec<u8> {
        for x in 1u8..=255 {
            let mut lock = vec![0u8; 33];
            lock[0] = 0x02;
            lock[32] = x;
            if secp256k1_decompress_pubkey(&lock).is_err() {
                return lock;
            }
        }
        panic!("no small x off the curve");
    }

    fn bip340_keypair(fill: u8) -> (SchnorrSigningKey, [u8; 32]) {
        let sk = SchnorrSigningKey::from_bytes(&[fill; 32]).unwrap();
        let pk: [u8; 32] = sk.verifying_key().to_bytes().into();
        (sk, pk)
    }

    fn schnorr_sign_raw(sk: &SchnorrSigningKey, msg: &[u8; 32], aux: &[u8; 32]) -> Vec<u8> {
        sk.sign_raw(msg, aux).unwrap().to_bytes().to_vec()
    }

    fn ptlc_unlock_message_for_contract(
        chain_identifier: u64,
        contract: Address,
        point_type: u8,
        id: Hash,
        destination: Address,
    ) -> [u8; 32] {
        let chain_bytes = uint64_to_bytes(chain_identifier);
        let preimage = join_bytes(&[
            PTLC_UNLOCK_MESSAGE_DOMAIN.as_bytes(),
            &chain_bytes,
            contract.bytes(),
            &[point_type],
            id.bytes(),
            destination.bytes(),
        ]);
        hash_bytes(&preimage)
    }

    fn ptlc_reclaim_message_for_contract(
        chain_identifier: u64,
        contract: Address,
        reclaim_point_type: u8,
        entry: &PtlcInfo,
    ) -> [u8; 32] {
        let chain_bytes = uint64_to_bytes(chain_identifier);
        let amount_bytes = big_int_to_bytes(&entry.amount);
        let exp_bytes = uint64_to_bytes(entry.expiration_time as u64);
        let preimage = join_bytes(&[
            PTLC_RECLAIM_MESSAGE_DOMAIN.as_bytes(),
            &chain_bytes,
            contract.bytes(),
            &[reclaim_point_type],
            entry.time_locked.bytes(),
            entry.destination.bytes(),
            entry.token_standard.bytes(),
            &amount_bytes,
            &exp_bytes,
            &[entry.point_type],
            &entry.point_lock,
        ]);
        hash_bytes(&preimage)
    }

    struct TestPtlcContext {
        account: Arc<dyn Account>,
        momentum: NomMomentum,
        params: Arc<ProtocolParams>,
    }

    impl TestPtlcContext {
        fn new(chain_identifier: u64, timestamp_unix: i64) -> Self {
            let m = NomMomentum {
                chain_identifier,
                timestamp_unix: timestamp_unix as u64,
                timestamp: Some(unix_secs_to_system_time(timestamp_unix)),
                ..Default::default()
            };
            Self {
                account: new_account_store(PTLC_CONTRACT, new_mem_db()),
                momentum: m,
                params: Arc::new(ProtocolParams::alphanet()),
            }
        }

        fn set_time(&mut self, timestamp_unix: i64) {
            self.momentum.timestamp_unix = timestamp_unix as u64;
            self.momentum.timestamp = Some(unix_secs_to_system_time(timestamp_unix));
        }
    }

    impl Account for TestPtlcContext {
        fn address(&self) -> Address {
            self.account.address()
        }
        fn identifier(&self) -> HashHeight {
            self.account.identifier()
        }
        fn frontier(&self) -> Result<Option<AccountBlock>, ChainError> {
            self.account.frontier()
        }
        fn by_hash(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
            self.account.by_hash(hash)
        }
        fn by_height(&self, height: u64) -> Result<Option<AccountBlock>, ChainError> {
            self.account.by_height(height)
        }
        fn more_by_height(&self, height: u64, count: u64) -> Result<Vec<AccountBlock>, ChainError> {
            self.account.more_by_height(height, count)
        }
        fn get_balance(&self, ts: ZenonTokenStandard) -> Result<BigInt, ChainError> {
            self.account.get_balance(ts)
        }
        fn set_balance(&self, ts: ZenonTokenStandard, amount: &BigInt) -> Result<(), ChainError> {
            self.account.set_balance(ts, amount)
        }
        fn get_balance_map(&self) -> Result<HashMap<ZenonTokenStandard, BigInt>, ChainError> {
            self.account.get_balance_map()
        }
        fn storage(&self) -> Arc<dyn Db> {
            self.account.storage()
        }
        fn get_chain_plasma(&self) -> Result<BigInt, ChainError> {
            self.account.get_chain_plasma()
        }
        fn add_chain_plasma(&self, add: u64) -> Result<(), ChainError> {
            self.account.add_chain_plasma(add)
        }
        fn is_received(&self, hash: Hash) -> bool {
            self.account.is_received(hash)
        }
        fn mark_as_received(&self, hash: Hash) -> Result<(), ChainError> {
            self.account.mark_as_received(hash)
        }
        fn sequencer_front(
            &self,
            mailbox: &dyn AccountMailbox,
        ) -> Result<Option<AccountHeader>, ChainError> {
            self.account.sequencer_front(mailbox)
        }
        fn sequencer_pop_front(&self) {
            self.account.sequencer_pop_front()
        }
        fn snapshot(&self) -> Arc<dyn Account> {
            self.account.snapshot()
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            self.account.changes()
        }
        fn apply(&self, patch: &Patch) -> Result<(), ChainError> {
            self.account.apply(patch)
        }
    }

    impl PillarReader for TestPtlcContext {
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

    impl AccountVmContext for TestPtlcContext {
        fn params(&self) -> &Arc<ProtocolParams> {
            &self.params
        }
        fn cache_store(&self) -> Option<Arc<dyn Cache>> {
            None
        }
        fn momentum_store(&self) -> Option<Arc<dyn Momentum>> {
            None
        }
        fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
            Ok(Some(self.momentum.clone()))
        }
        fn get_genesis_momentum(&self) -> NomMomentum {
            self.momentum.clone()
        }
        fn save(&mut self) {}
        fn reset(&mut self) {}
        fn done(&mut self) {}
        fn add_balance(&self, _: &ZenonTokenStandard, _: &BigInt) {}
        fn sub_balance(&self, _: &ZenonTokenStandard, _: &BigInt) {}
        fn is_accelerator_spork_enforced(&self) -> bool {
            true
        }
        fn is_htlc_spork_enforced(&self) -> bool {
            true
        }
        fn is_bridge_and_liquidity_spork_enforced(&self) -> bool {
            true
        }
        fn is_dynamic_plasma_spork_enforced(&self) -> bool {
            false
        }
        fn is_ptlc_spork_enforced(&self) -> bool {
            true
        }
    }

    fn assert_vm_err<T: std::fmt::Debug>(res: VmResult<T>, want: Option<VmError>) {
        match want {
            None => assert!(res.is_ok(), "expected Ok, got {res:?}"),
            Some(w) => {
                let err = res.expect_err("expected Err, got Ok");
                assert!(err.is_vm_error(w), "got {err:?}, want {w:?}");
            }
        }
    }

    // === ptlc_test.go ports ===

    #[test]
    fn ptlc_point_type() {
        let user1 = user_key(1);
        let mut ptlc = CreatePtlcParam {
            expiration_time: 1_000_000_000,
            point_type: POINT_TYPE_ED25519,
            point_lock: user1.public.to_vec(),
            destination: ZERO_ADDRESS,
        };
        assert_vm_err(check_ptlc(&ptlc), None);
        let (_, bip340_pk) = bip340_keypair(3);
        ptlc.point_type = POINT_TYPE_BIP340;
        ptlc.point_lock = bip340_pk.to_vec();
        assert_vm_err(check_ptlc(&ptlc), None);
        ptlc.point_type = 3;
        assert_vm_err(check_ptlc(&ptlc), Some(VmError::InvalidPointType));
    }

    #[test]
    fn ptlc_lock_length() {
        let user1 = user_key(1);
        let mut ptlc = CreatePtlcParam {
            expiration_time: 1_000_000_000,
            point_type: POINT_TYPE_ED25519,
            point_lock: user1.public[1..].to_vec(),
            destination: ZERO_ADDRESS,
        };
        assert_vm_err(check_ptlc(&ptlc), Some(VmError::InvalidPointLock));
        ptlc.point_type = POINT_TYPE_BIP340;
        assert_vm_err(check_ptlc(&ptlc), Some(VmError::InvalidPointLock));
    }

    #[test]
    fn ptlc_create_rejects_invalid_bip340_point() {
        let invalid_point = vec![0xffu8; 32];
        let param = CreatePtlcParam {
            expiration_time: 1_000_000_000,
            point_type: POINT_TYPE_BIP340,
            point_lock: invalid_point,
            destination: ZERO_ADDRESS,
        };
        assert_vm_err(check_ptlc(&param), Some(VmError::InvalidPointLock));

        let mut blk = AccountBlock {
            data: param.pack().unwrap(),
            amount: BigInt::from(1),
            token_standard: ZNN_TOKEN_STANDARD,
            ..Default::default()
        };
        let method = CreatePtlcMethod {
            method_name: CREATE_PTLC_METHOD_NAME,
        };
        assert_vm_err(
            method.validate_send_block(&mut blk, &ProtocolParams::alphanet()),
            Some(VmError::InvalidPointLock),
        );
    }

    #[test]
    fn ptlc_stored_info_validation() {
        let user1 = user_key(1);
        let mut info = PtlcInfo {
            id: Hash::ZERO,
            time_locked: user1.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: BigInt::from(1),
            expiration_time: 1_000_000_000,
            point_type: POINT_TYPE_ED25519,
            point_lock: user1.public.to_vec(),
            destination: ZERO_ADDRESS,
        };
        assert_vm_err(check_stored_ptlc_info(&info), None);

        info.point_type = 99;
        assert_vm_err(
            check_stored_ptlc_info(&info),
            Some(VmError::InvalidPointType),
        );

        info.point_type = POINT_TYPE_ED25519;
        info.point_lock = user1.public[1..].to_vec();
        assert_vm_err(
            check_stored_ptlc_info(&info),
            Some(VmError::InvalidPointLock),
        );

        info.point_lock = user1.public.to_vec();
        info.amount = BigInt::ZERO;
        assert_vm_err(
            check_stored_ptlc_info(&info),
            Some(VmError::InvalidTokenOrAmount),
        );

        info.amount = BigInt::from(1);
        info.expiration_time = 0;
        assert_vm_err(
            check_stored_ptlc_info(&info),
            Some(VmError::InvalidExpirationTime),
        );
    }

    #[test]
    fn ptlc_verify_signature_stable_errors() {
        let user1 = user_key(1);
        let id = Hash::ZERO;
        let destination = user1.address;
        let chain_id = 100u64;
        let (sk, pk) = bip340_keypair(1);

        let mut info = PtlcInfo {
            id,
            time_locked: user1.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: BigInt::from(1),
            expiration_time: 1_000_000_000,
            point_type: POINT_TYPE_BIP340,
            point_lock: pk.to_vec(),
            destination: ZERO_ADDRESS,
        };
        let message =
            definition::get_ptlc_unlock_message(chain_id, info.point_type, id, destination);

        assert_vm_err(
            verify_ptlc_witness(&info, chain_id, id, destination, &[0xffu8; 64]),
            Some(VmError::InvalidPointSignature),
        );

        let sig = schnorr_sign_raw(&sk, &message, &[0u8; 32]);
        info.point_lock = vec![0xffu8; 32];
        assert_vm_err(
            verify_ptlc_witness(&info, chain_id, id, destination, &sig),
            Some(VmError::InvalidPointLock),
        );

        // Both invalid sig (r >= p, s >= n) and invalid pubkey -> signature error takes precedence!
        assert_vm_err(
            verify_ptlc_witness(&info, chain_id, id, destination, &[0xffu8; 64]),
            Some(VmError::InvalidPointSignature),
        );

        // Zero signature ([0u8; 64] has r < p, s < n, accepted by btcec/v2/schnorr.ParseSignature)
        // paired with invalid pubkey -> InvalidPointLock takes precedence!
        assert_vm_err(
            verify_bip340_signature(&message, &[0xffu8; 32], &[0u8; 64]),
            Some(VmError::InvalidPointLock),
        );
        // Zero signature paired with valid pubkey -> InvalidPointSignature.
        assert_vm_err(
            verify_bip340_signature(&message, &pk, &[0u8; 64]),
            Some(VmError::InvalidPointSignature),
        );

        info.point_type = 99;
        assert_vm_err(
            verify_ptlc_witness(&info, chain_id, id, destination, &[]),
            Some(VmError::InvalidPointType),
        );
    }

    #[test]
    fn ptlc_verify_signature_rejects_wrong_domain_fields() {
        let user1 = user_key(1);
        let chain_id = 100u64;
        let id = Hash::new(b"ptlc-domain-id");
        let other_id = Hash::new(b"ptlc-domain-other-id");
        let destination = user1.address;

        let ed_info = PtlcInfo {
            id,
            time_locked: user1.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: BigInt::from(1),
            expiration_time: 1_000_000_000,
            point_type: POINT_TYPE_ED25519,
            point_lock: user1.public.to_vec(),
            destination: ZERO_ADDRESS,
        };

        assert_vm_err(
            verify_ptlc_witness(
                &ed_info,
                chain_id,
                id,
                destination,
                &user1.sign(&ptlc_unlock_message_for_contract(
                    chain_id,
                    HTLC_CONTRACT,
                    POINT_TYPE_ED25519,
                    id,
                    destination,
                )),
            ),
            Some(VmError::InvalidPointSignature),
        );
        assert_vm_err(
            verify_ptlc_witness(
                &ed_info,
                chain_id,
                id,
                destination,
                &user1.sign(&definition::get_ptlc_unlock_message(
                    chain_id,
                    POINT_TYPE_BIP340,
                    id,
                    destination,
                )),
            ),
            Some(VmError::InvalidPointSignature),
        );
        assert_vm_err(
            verify_ptlc_witness(
                &ed_info,
                chain_id,
                id,
                destination,
                &user1.sign(&definition::get_ptlc_unlock_message(
                    chain_id,
                    POINT_TYPE_ED25519,
                    other_id,
                    destination,
                )),
            ),
            Some(VmError::InvalidPointSignature),
        );

        let (sk, pk) = bip340_keypair(2);
        let bip340_info = PtlcInfo {
            point_type: POINT_TYPE_BIP340,
            point_lock: pk.to_vec(),
            ..ed_info
        };

        let wrong_contract = schnorr_sign_raw(
            &sk,
            &ptlc_unlock_message_for_contract(
                chain_id,
                HTLC_CONTRACT,
                POINT_TYPE_BIP340,
                id,
                destination,
            ),
            &[0u8; 32],
        );
        assert_vm_err(
            verify_ptlc_witness(&bip340_info, chain_id, id, destination, &wrong_contract),
            Some(VmError::InvalidPointSignature),
        );

        let wrong_pt = schnorr_sign_raw(
            &sk,
            &definition::get_ptlc_unlock_message(chain_id, POINT_TYPE_ED25519, id, destination),
            &[0u8; 32],
        );
        assert_vm_err(
            verify_ptlc_witness(&bip340_info, chain_id, id, destination, &wrong_pt),
            Some(VmError::InvalidPointSignature),
        );

        let wrong_id = schnorr_sign_raw(
            &sk,
            &definition::get_ptlc_unlock_message(
                chain_id,
                POINT_TYPE_BIP340,
                other_id,
                destination,
            ),
            &[0u8; 32],
        );
        assert_vm_err(
            verify_ptlc_witness(&bip340_info, chain_id, id, destination, &wrong_id),
            Some(VmError::InvalidPointSignature),
        );
    }

    #[test]
    fn ptlc_witness_is_destination_bound_and_not_portable() {
        let user1 = user_key(1);
        let chain_id = 100u64;
        let id_a = Hash::new(b"ptlc-entry-a");
        let id_b = Hash::new(b"ptlc-entry-b");
        let dest_a = user1.address;
        let dest_b = HTLC_CONTRACT;

        let info = PtlcInfo {
            id: id_a,
            time_locked: user1.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: BigInt::from(1),
            expiration_time: 1_000_000_000,
            point_type: POINT_TYPE_ED25519,
            point_lock: user1.public.to_vec(),
            destination: ZERO_ADDRESS,
        };

        let sig_a = user1.sign(&definition::get_ptlc_unlock_message(
            chain_id,
            info.point_type,
            id_a,
            dest_a,
        ));
        let sig_b = user1.sign(&definition::get_ptlc_unlock_message(
            chain_id,
            info.point_type,
            id_a,
            dest_b,
        ));
        assert_ne!(sig_a, sig_b);

        assert_vm_err(
            verify_ptlc_witness(&info, chain_id, id_a, dest_a, &sig_a),
            None,
        );
        assert_vm_err(
            verify_ptlc_witness(&info, chain_id, id_a, dest_b, &sig_a),
            Some(VmError::InvalidPointSignature),
        );
        assert_vm_err(
            verify_ptlc_witness(&info, chain_id, id_a, dest_b, &sig_b),
            None,
        );
        assert_vm_err(
            verify_ptlc_witness(&info, chain_id, id_b, dest_a, &sig_a),
            Some(VmError::InvalidPointSignature),
        );
    }

    #[test]
    fn ptlc_validate_amount_guards() {
        let user1 = user_key(1);
        let id = Hash::ZERO;
        let sig = vec![1u8; 64];
        let params = ProtocolParams::alphanet();

        let create_data = CreatePtlcParam {
            expiration_time: 1_000_000_000,
            point_type: POINT_TYPE_ED25519,
            point_lock: user1.public.to_vec(),
            destination: ZERO_ADDRESS,
        }
        .pack()
        .unwrap();
        let reclaim_data = ABI_PTLC.pack_method_panic(RECLAIM_PTLC_METHOD_NAME, &[id.into()]);
        let unlock_data = UnlockPtlcParam {
            id,
            signature: sig.clone(),
        }
        .pack()
        .unwrap();
        let proxy_data = ProxyUnlockPtlcParam {
            id,
            destination: user1.address,
            signature: sig,
        }
        .pack()
        .unwrap();

        let create = CreatePtlcMethod {
            method_name: CREATE_PTLC_METHOD_NAME,
        };
        let reclaim = ReclaimPtlcMethod {
            method_name: RECLAIM_PTLC_METHOD_NAME,
        };
        let unlock = UnlockPtlcMethod {
            method_name: UNLOCK_PTLC_METHOD_NAME,
        };
        let proxy = ProxyUnlockPtlcMethod {
            method_name: PROXY_UNLOCK_PTLC_METHOD_NAME,
        };

        for (method, data, amount, want) in [
            (
                &create as &dyn EmbeddedMethod,
                &create_data,
                BigInt::ZERO,
                Some(VmError::InvalidTokenOrAmount),
            ),
            (
                &create,
                &create_data,
                BigInt::from(-1),
                Some(VmError::InvalidTokenOrAmount),
            ),
            (&create, &create_data, BigInt::from(1), None),
            (
                &reclaim,
                &reclaim_data,
                BigInt::from(1),
                Some(VmError::InvalidTokenOrAmount),
            ),
            (
                &reclaim,
                &reclaim_data,
                BigInt::from(-1),
                Some(VmError::InvalidTokenOrAmount),
            ),
            (&reclaim, &reclaim_data, BigInt::ZERO, None),
            (
                &unlock,
                &unlock_data,
                BigInt::from(1),
                Some(VmError::InvalidTokenOrAmount),
            ),
            (
                &unlock,
                &unlock_data,
                BigInt::from(-1),
                Some(VmError::InvalidTokenOrAmount),
            ),
            (&unlock, &unlock_data, BigInt::ZERO, None),
            (
                &proxy,
                &proxy_data,
                BigInt::from(1),
                Some(VmError::InvalidTokenOrAmount),
            ),
            (
                &proxy,
                &proxy_data,
                BigInt::from(-1),
                Some(VmError::InvalidTokenOrAmount),
            ),
            (&proxy, &proxy_data, BigInt::ZERO, None),
        ] {
            let mut blk = AccountBlock {
                data: data.clone(),
                amount,
                token_standard: ZNN_TOKEN_STANDARD,
                ..Default::default()
            };
            assert_vm_err(method.validate_send_block(&mut blk, &params), want);
        }
    }

    #[test]
    fn ptlc_bip340_official_vectors() {
        const MSG0: &str = "0000000000000000000000000000000000000000000000000000000000000000";
        const MSG1: &str = "243F6A8885A308D313198A2E03707344A4093822299F31D0082EFA98EC4E6C89";
        const PK0: &str = "F9308A019258C31049344F85F89D5229B531C845836F99B08601F113BCE036F9";
        const PK1: &str = "DFF1D77F2A671C5F36183726DB2341BE58FEAE1DA2DECED843240F7B502BA659";

        for (pk, msg, sig, want) in [
            (
                PK0,
                MSG0,
                "E907831F80848D1069A5371B402410364BDF1C5F8307B0084C55F1CE2DCA821525F66A4A85EA8B71E482A74F382D2CE5EBEEE8FDB2172F477DF4900D310536C0",
                None,
            ),
            (
                "25D1DFF95105F5253C4022F628A996AD3A0D95FBF21D468A1B33F8C160D8F517",
                "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF",
                "7EB0509757E246F19449885651611CB965ECC1A187DD51B64FDA1EDC9637D5EC97582B9CB13DB3933705B32BA982AF5AF25FD78881EBB32771FC5922EFC66EA3",
                None,
            ),
            (
                PK1,
                MSG1,
                "1FA62E331EDBC21C394792D2AB1100A7B432B013DF3F6FF4F99FCB33E0E1515F28890B3EDB6E7189B630448B515CE4F8622A954CFE545735AAEA5134FCCDB2BD",
                Some(VmError::InvalidPointSignature),
            ),
            (
                PK0,
                "0100000000000000000000000000000000000000000000000000000000000000",
                "E907831F80848D1069A5371B402410364BDF1C5F8307B0084C55F1CE2DCA821525F66A4A85EA8B71E482A74F382D2CE5EBEEE8FDB2172F477DF4900D310536C0",
                Some(VmError::InvalidPointSignature),
            ),
            (
                PK1,
                MSG0,
                "E907831F80848D1069A5371B402410364BDF1C5F8307B0084C55F1CE2DCA821525F66A4A85EA8B71E482A74F382D2CE5EBEEE8FDB2172F477DF4900D310536C0",
                Some(VmError::InvalidPointSignature),
            ),
            (
                "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC30",
                MSG1,
                "6CFF5C3BA86C69EA4B7376F31A9BCB4F74C1976089B2D9963DA2E5543E17776969E89B4C5564D00349106B8497785DD7D1D713A8AE82B32FA79D5F7FC407D39B",
                Some(VmError::InvalidPointLock),
            ),
        ] {
            assert_vm_err(
                verify_bip340_signature(
                    &hex::decode(msg).unwrap(),
                    &hex::decode(pk).unwrap(),
                    &hex::decode(sig).unwrap(),
                ),
                want,
            );
        }
    }

    #[test]
    fn ptlc_corrupt_stored_unlock_reclaim_double_unlock_and_races() {
        let user1 = user_key(1);
        let chain_id = 100u64;

        // Corrupt stored point type rejected on unlock.
        {
            let id = Hash::new(b"corrupt-point-type");
            let ctx = TestPtlcContext::new(chain_id, 100);
            PtlcInfo {
                id,
                time_locked: user1.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: BigInt::from(1),
                expiration_time: 200,
                point_type: 99,
                point_lock: user1.public.to_vec(),
                destination: ZERO_ADDRESS,
            }
            .save(&*ctx.storage())
            .unwrap();
            let blk = AccountBlock {
                address: user1.address,
                ..Default::default()
            };
            assert_vm_err(
                unlock_ptlc(&ctx, &blk, id, user1.address, &[]),
                Some(VmError::InvalidPointType),
            );
        }

        // Reclaim succeeds independent of corrupt point fields.
        {
            let id = Hash::new(b"reclaim-corrupt-point-fields");
            let mut ctx = TestPtlcContext::new(chain_id, 200);
            PtlcInfo {
                id,
                time_locked: user1.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: BigInt::from(1),
                expiration_time: 100,
                point_type: 99,
                point_lock: vec![0xffu8; 17],
                destination: ZERO_ADDRESS,
            }
            .save(&*ctx.storage())
            .unwrap();
            let mut blk = AccountBlock {
                address: user1.address,
                data: ABI_PTLC.pack_method_panic(RECLAIM_PTLC_METHOD_NAME, &[id.into()]),
                amount: BigInt::ZERO,
                ..Default::default()
            };
            let blocks = ReclaimPtlcMethod {
                method_name: RECLAIM_PTLC_METHOD_NAME,
            }
            .receive_block(&mut ctx, &mut blk)
            .unwrap();
            assert_eq!(blocks.len(), 1);
            assert_eq!(blocks[0].to_address, user1.address);
            assert_eq!(blocks[0].amount, BigInt::from(1));
            assert!(matches!(
                definition::get_ptlc_info(&*ctx.storage(), id),
                Err(DefinitionError::Vm(VmError::DataNonExistent))
            ));
        }

        // Double unlock deletes before second withdrawal.
        {
            let id = Hash::new(b"double-unlock");
            let ctx = TestPtlcContext::new(chain_id, 100);
            let info = PtlcInfo {
                id,
                time_locked: user1.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: BigInt::from(1),
                expiration_time: 200,
                point_type: POINT_TYPE_ED25519,
                point_lock: user1.public.to_vec(),
                destination: ZERO_ADDRESS,
            };
            info.save(&*ctx.storage()).unwrap();
            let sig = user1.sign(&definition::get_ptlc_unlock_message(
                chain_id,
                info.point_type,
                id,
                user1.address,
            ));
            let blk = AccountBlock {
                address: user1.address,
                ..Default::default()
            };
            let blocks = unlock_ptlc(&ctx, &blk, id, user1.address, &sig).unwrap();
            assert_eq!(blocks.len(), 1);
            assert_vm_err(
                unlock_ptlc(&ctx, &blk, id, user1.address, &sig),
                Some(VmError::DataNonExistent),
            );
        }

        // Unlock-then-reclaim and reclaim-then-unlock races.
        {
            let unlocked_id = Hash::new(b"unlock-before-reclaim");
            let mut ctx = TestPtlcContext::new(chain_id, 100);
            PtlcInfo {
                id: unlocked_id,
                time_locked: user1.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: BigInt::from(1),
                expiration_time: 200,
                point_type: POINT_TYPE_ED25519,
                point_lock: user1.public.to_vec(),
                destination: ZERO_ADDRESS,
            }
            .save(&*ctx.storage())
            .unwrap();
            let sig = user1.sign(&definition::get_ptlc_unlock_message(
                chain_id,
                POINT_TYPE_ED25519,
                unlocked_id,
                user1.address,
            ));
            unlock_ptlc(
                &ctx,
                &AccountBlock {
                    address: user1.address,
                    ..Default::default()
                },
                unlocked_id,
                user1.address,
                &sig,
            )
            .unwrap();
            let mut reclaim_blk = AccountBlock {
                address: user1.address,
                data: ABI_PTLC.pack_method_panic(RECLAIM_PTLC_METHOD_NAME, &[unlocked_id.into()]),
                amount: BigInt::ZERO,
                ..Default::default()
            };
            assert_vm_err(
                ReclaimPtlcMethod {
                    method_name: RECLAIM_PTLC_METHOD_NAME,
                }
                .receive_block(&mut ctx, &mut reclaim_blk),
                Some(VmError::DataNonExistent),
            );

            let reclaimed_id = Hash::new(b"reclaim-before-unlock");
            let mut ctx2 = TestPtlcContext::new(chain_id, 200);
            PtlcInfo {
                id: reclaimed_id,
                time_locked: user1.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: BigInt::from(1),
                expiration_time: 100,
                point_type: POINT_TYPE_ED25519,
                point_lock: user1.public.to_vec(),
                destination: ZERO_ADDRESS,
            }
            .save(&*ctx2.storage())
            .unwrap();
            let mut reclaim_blk2 = AccountBlock {
                address: user1.address,
                data: ABI_PTLC.pack_method_panic(RECLAIM_PTLC_METHOD_NAME, &[reclaimed_id.into()]),
                amount: BigInt::ZERO,
                ..Default::default()
            };
            ReclaimPtlcMethod {
                method_name: RECLAIM_PTLC_METHOD_NAME,
            }
            .receive_block(&mut ctx2, &mut reclaim_blk2)
            .unwrap();
            let sig2 = user1.sign(&definition::get_ptlc_unlock_message(
                chain_id,
                POINT_TYPE_ED25519,
                reclaimed_id,
                user1.address,
            ));
            assert_vm_err(
                unlock_ptlc(
                    &ctx2,
                    &AccountBlock {
                        address: user1.address,
                        ..Default::default()
                    },
                    reclaimed_id,
                    user1.address,
                    &sig2,
                ),
                Some(VmError::DataNonExistent),
            );
        }
    }

    #[test]
    fn ptlc_create_expiration_boundary() {
        let user1 = user_key(1);
        let method = CreatePtlcMethod {
            method_name: CREATE_PTLC_METHOD_NAME,
        };
        for (name, now, expiration, want) in [
            ("before expiration", 100i64, 101i64, None),
            (
                "at expiration",
                100,
                100,
                Some(VmError::InvalidExpirationTime),
            ),
            (
                "after expiration",
                100,
                99,
                Some(VmError::InvalidExpirationTime),
            ),
        ] {
            let mut ctx = TestPtlcContext::new(100, now);
            let id = Hash::new(name.as_bytes());
            let mut send_block = AccountBlock {
                address: user1.address,
                hash: id,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: BigInt::from(1),
                data: CreatePtlcParam {
                    expiration_time: expiration,
                    point_type: POINT_TYPE_ED25519,
                    point_lock: user1.public.to_vec(),
                    destination: ZERO_ADDRESS,
                }
                .pack()
                .unwrap(),
                ..Default::default()
            };
            let res = method.receive_block(&mut ctx, &mut send_block);
            if want.is_none() {
                assert!(res.unwrap().is_empty());
                let info = definition::get_ptlc_info(&*ctx.storage(), id).unwrap();
                assert_eq!(info.expiration_time, expiration);
            } else {
                assert_vm_err(res, want);
            }
        }
    }

    // === ptlc_point_test.go ports ===

    #[test]
    fn ptlc_point_scalar_rules() {
        let user1 = user_key(1);
        let secret = point_scalar(123_456_789);
        let lock = point_of(&secret);

        let arr: [u8; 32] = secret.as_slice().try_into().unwrap();
        let neg = (-Scalar::from_repr(k256::FieldBytes::from(arr)).unwrap())
            .to_bytes()
            .to_vec();

        let mut plus_order = vec![0u8; 32];
        let mut carry = 0u16;
        for i in (0..32).rev() {
            let sum = secret[i] as u16 + SECP256K1_GROUP_ORDER[i] as u16 + carry;
            plus_order[i] = sum as u8;
            carry = sum >> 8;
        }
        assert_eq!(carry, 0);

        let mut prefixed = vec![0u8];
        prefixed.extend_from_slice(&secret);

        for (witness, want) in [
            (secret.clone(), None),
            (point_scalar(123_456_788), Some(VmError::InvalidPointScalar)),
            (neg, Some(VmError::InvalidPointScalar)),
            (vec![0u8; 32], Some(VmError::InvalidPointScalar)),
            (
                SECP256K1_GROUP_ORDER.to_vec(),
                Some(VmError::InvalidPointScalar),
            ),
            (plus_order, Some(VmError::InvalidPointScalar)),
            (secret[1..].to_vec(), Some(VmError::InvalidPointScalar)),
            (prefixed, Some(VmError::InvalidPointScalar)),
            (Vec::new(), Some(VmError::InvalidPointScalar)),
            (vec![1u8; 64], Some(VmError::InvalidPointScalar)),
        ] {
            assert_vm_err(verify_point_scalar(&lock, &witness), want);
        }

        let info = PtlcInfo {
            id: Hash::new(b"point"),
            time_locked: user1.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: BigInt::from(1),
            expiration_time: 1_000_000_000,
            point_type: POINT_TYPE_SECP256K1_POINT,
            point_lock: lock,
            destination: user1.address,
        };
        for chain in [1u64, 69] {
            for dest in [user1.address, PLASMA_CONTRACT] {
                assert_vm_err(
                    verify_ptlc_witness(&info, chain, Hash::new(b"other"), dest, &secret),
                    None,
                );
            }
        }
        assert_vm_err(
            verify_ptlc_witness(&info, 1, info.id, user1.address, &[1u8; 64]),
            Some(VmError::InvalidPointScalar),
        );
    }

    #[test]
    fn ptlc_point_lock_encoding() {
        let lock = point_of(&point_scalar(7));
        let uncompressed = secp256k1_decompress_pubkey(&lock).unwrap().to_vec();
        let mut other_prefix = lock.clone();
        other_prefix[0] ^= 1;
        let mut hybrid = lock.clone();
        hybrid[0] = 0x06;
        let mut prefix_04 = vec![0x04];
        prefix_04.extend_from_slice(&lock[1..]);
        let mut prefix_00 = vec![0x00];
        prefix_00.extend_from_slice(&lock[1..]);
        let mut at_prime = vec![0x02];
        at_prime.extend_from_slice(&[0xffu8; 32]);

        for (candidate, want) in [
            (lock.clone(), None),
            (other_prefix, None),
            (uncompressed, Some(VmError::InvalidPointLock)),
            (lock[1..].to_vec(), Some(VmError::InvalidPointLock)),
            (prefix_04, Some(VmError::InvalidPointLock)),
            (hybrid, Some(VmError::InvalidPointLock)),
            (prefix_00, Some(VmError::InvalidPointLock)),
            (off_curve_x(), Some(VmError::InvalidPointLock)),
            (at_prime, Some(VmError::InvalidPointLock)),
            (Vec::new(), Some(VmError::InvalidPointLock)),
        ] {
            assert_vm_err(
                check_point_lock(POINT_TYPE_SECP256K1_POINT, &candidate),
                want,
            );
        }
    }

    #[test]
    fn ptlc_destination_rules() {
        let user1 = user_key(1);
        let point = point_of(&point_scalar(7));
        let bip340 = point[1..].to_vec();
        let unreg = addr_with_prefix(CONTRACT_ADDR_BYTE, [1, 0, 0, 0]);
        let res_first = addr_with_prefix(CONTRACT_ADDR_BYTE + 1, [1, 0, 0, 0]);
        let res_last = addr_with_prefix(0xff, [1, 0, 0, 0]);

        for (point_type, lock, destination, want) in [
            (
                POINT_TYPE_SECP256K1_POINT,
                point.clone(),
                ZERO_ADDRESS,
                Some(VmError::InvalidDestination),
            ),
            (
                POINT_TYPE_SECP256K1_POINT,
                point.clone(),
                user1.address,
                None,
            ),
            (
                POINT_TYPE_SECP256K1_POINT,
                point.clone(),
                PTLC_CONTRACT,
                Some(VmError::InvalidDestination),
            ),
            (POINT_TYPE_BIP340, bip340.clone(), ZERO_ADDRESS, None),
            (POINT_TYPE_BIP340, bip340.clone(), user1.address, None),
            (
                POINT_TYPE_BIP340,
                bip340.clone(),
                HTLC_CONTRACT,
                Some(VmError::InvalidDestination),
            ),
            (
                POINT_TYPE_ED25519,
                user1.public.to_vec(),
                ZERO_ADDRESS,
                None,
            ),
            (
                POINT_TYPE_ED25519,
                user1.public.to_vec(),
                user1.address,
                None,
            ),
            (
                POINT_TYPE_ED25519,
                user1.public.to_vec(),
                PLASMA_CONTRACT,
                Some(VmError::InvalidDestination),
            ),
            (
                POINT_TYPE_BIP340,
                bip340.clone(),
                unreg,
                Some(VmError::InvalidDestination),
            ),
            (
                POINT_TYPE_SECP256K1_POINT,
                point.clone(),
                res_first,
                Some(VmError::InvalidDestination),
            ),
            (
                POINT_TYPE_SECP256K1_POINT,
                point.clone(),
                res_last,
                Some(VmError::InvalidDestination),
            ),
            (
                POINT_TYPE_BIP340,
                bip340.clone(),
                res_first,
                Some(VmError::InvalidDestination),
            ),
            (
                POINT_TYPE_BIP340,
                bip340,
                res_last,
                Some(VmError::InvalidDestination),
            ),
            (
                POINT_TYPE_ED25519,
                user1.public.to_vec(),
                res_first,
                Some(VmError::InvalidDestination),
            ),
            (
                POINT_TYPE_ED25519,
                user1.public.to_vec(),
                res_last,
                Some(VmError::InvalidDestination),
            ),
            (
                POINT_TYPE_SECP256K1_POINT,
                point[1..].to_vec(),
                ZERO_ADDRESS,
                Some(VmError::InvalidPointLock),
            ),
        ] {
            let param = CreatePtlcParam {
                expiration_time: 1_000_000_000,
                point_type,
                point_lock: lock.clone(),
                destination,
            };
            assert_vm_err(check_ptlc(&param), want);
            let stored = PtlcInfo {
                id: Hash::ZERO,
                time_locked: user1.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: BigInt::from(1),
                expiration_time: 1_000_000_000,
                point_type,
                point_lock: lock,
                destination,
            };
            assert_vm_err(check_stored_ptlc_info(&stored), want);
        }
    }

    // === ptlc_hardening_test.go ports ===

    #[test]
    fn ptlc_unlock_witness_size_bound() {
        let user1 = user_key(1);
        let id = Hash::new(b"witness-size");
        let params = ProtocolParams::alphanet();
        let unlock = UnlockPtlcMethod {
            method_name: UNLOCK_PTLC_METHOD_NAME,
        };
        let proxy = ProxyUnlockPtlcMethod {
            method_name: PROXY_UNLOCK_PTLC_METHOD_NAME,
        };

        for (size, want) in [
            (0usize, Some(VmError::InvalidPointSignature)),
            (31, Some(VmError::InvalidPointSignature)),
            (32, None),
            (33, Some(VmError::InvalidPointSignature)),
            (63, Some(VmError::InvalidPointSignature)),
            (64, None),
            (65, Some(VmError::InvalidPointSignature)),
            (MAX_DATA_LENGTH + 1, Some(VmError::InvalidPointSignature)),
        ] {
            let w = vec![1u8; size];
            let mut u_blk = AccountBlock {
                amount: BigInt::ZERO,
                data: UnlockPtlcParam {
                    id,
                    signature: w.clone(),
                }
                .pack()
                .unwrap(),
                ..Default::default()
            };
            let u_len = u_blk.data.len();
            assert_vm_err(unlock.validate_send_block(&mut u_blk, &params), want);
            if want.is_some() {
                assert_eq!(u_blk.data.len(), u_len);
            }

            let mut p_blk = AccountBlock {
                amount: BigInt::ZERO,
                data: ProxyUnlockPtlcParam {
                    id,
                    destination: user1.address,
                    signature: w,
                }
                .pack()
                .unwrap(),
                ..Default::default()
            };
            let p_len = p_blk.data.len();
            assert_vm_err(proxy.validate_send_block(&mut p_blk, &params), want);
            if want.is_some() {
                assert_eq!(p_blk.data.len(), p_len);
            }
        }
    }

    #[test]
    fn ptlc_ed25519_small_order_and_undecodable_locks_rejected() {
        let user1 = user_key(1);
        assert_vm_err(check_point_lock(POINT_TYPE_ED25519, &user1.public), None);

        // Non-canonical y = p + 18 (valid non-small-order point in filippo.io/edwards25519@v1.1.0).
        let y_p_plus_18 =
            hex::decode("ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f")
                .unwrap();
        assert_vm_err(check_point_lock(POINT_TYPE_ED25519, &y_p_plus_18), None);

        for (name, encoded) in ED25519_SMALL_ORDER_LOCKS {
            let lock = hex::decode(encoded).unwrap();
            assert_vm_err(
                check_point_lock(POINT_TYPE_ED25519, &lock),
                Some(VmError::InvalidPointLock),
            );
            let stored = PtlcInfo {
                id: Hash::ZERO,
                time_locked: user1.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: BigInt::from(1),
                expiration_time: 1_000_000_000,
                point_type: POINT_TYPE_ED25519,
                point_lock: lock,
                destination: ZERO_ADDRESS,
            };
            assert!(
                check_stored_ptlc_info(&stored)
                    .unwrap_err()
                    .is_vm_error(VmError::InvalidPointLock),
                "{name} was not rejected"
            );
        }

        // Undecodable off-curve y-coordinate.
        let undecodable = vec![0x02u8; 32];
        assert_vm_err(
            check_point_lock(POINT_TYPE_ED25519, &undecodable),
            Some(VmError::InvalidPointLock),
        );

        // Identity point allows forged Ed25519 sig under RFC 8032/ZIP-215, so Create must reject it.
        let identity = hex::decode(ED25519_SMALL_ORDER_LOCKS[0].1).unwrap();
        let mut forged = identity.clone();
        forged.extend_from_slice(&[0u8; 32]);
        let msg = definition::get_ptlc_unlock_message(
            100,
            POINT_TYPE_ED25519,
            Hash::new(b"any"),
            user1.address,
        );
        assert!(ed25519_verify(&identity, &msg, &forged));

        let mut create_blk = AccountBlock {
            amount: BigInt::from(1),
            data: CreatePtlcParam {
                expiration_time: 1_000_000_000,
                point_type: POINT_TYPE_ED25519,
                point_lock: identity,
                destination: ZERO_ADDRESS,
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        assert_vm_err(
            CreatePtlcMethod {
                method_name: CREATE_PTLC_METHOD_NAME,
            }
            .validate_send_block(&mut create_blk, &ProtocolParams::alphanet()),
            Some(VmError::InvalidPointLock),
        );
    }

    #[test]
    fn ptlc_ed25519_signature_scalar_out_of_range_and_bip340_alternate_nonce() {
        let user1 = user_key(1);
        let chain_id = 100u64;
        let id = Hash::new(b"s-out-of-range");
        let info = PtlcInfo {
            id,
            time_locked: user1.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: BigInt::from(1),
            expiration_time: 1_000_000_000,
            point_type: POINT_TYPE_ED25519,
            point_lock: user1.public.to_vec(),
            destination: ZERO_ADDRESS,
        };
        let sig = user1.sign(&definition::get_ptlc_unlock_message(
            chain_id,
            info.point_type,
            id,
            user1.address,
        ));
        assert_vm_err(
            verify_ptlc_witness(&info, chain_id, id, user1.address, &sig),
            None,
        );

        let mut shifted = sig.to_vec();
        let mut carry = 0u16;
        for i in 0..32 {
            let sum = shifted[32 + i] as u16 + ED25519_GROUP_ORDER[i] as u16 + carry;
            shifted[32 + i] = sum as u8;
            carry = sum >> 8;
        }
        assert_eq!(carry, 0);
        assert_vm_err(
            verify_ptlc_witness(&info, chain_id, id, user1.address, &shifted),
            Some(VmError::InvalidPointSignature),
        );

        // BIP-340 alternate nonces both accepted.
        let (sk, pk) = bip340_keypair(7);
        let id2 = Hash::new(b"bip340-alternate-nonce");
        let info2 = PtlcInfo {
            id: id2,
            point_type: POINT_TYPE_BIP340,
            point_lock: pk.to_vec(),
            ..info
        };
        let msg =
            definition::get_ptlc_unlock_message(chain_id, info2.point_type, id2, user1.address);
        let first = schnorr_sign_raw(&sk, &msg, &[1u8; 32]);
        let second = schnorr_sign_raw(&sk, &msg, &[2u8; 32]);
        assert_ne!(first, second);
        assert_vm_err(
            verify_ptlc_witness(&info2, chain_id, id2, user1.address, &first),
            None,
        );
        assert_vm_err(
            verify_ptlc_witness(&info2, chain_id, id2, user1.address, &second),
            None,
        );
    }

    #[test]
    fn ptlc_unpayable_destination_hardening() {
        let user1 = user_key(1);
        let unreg = unregistered_contract();
        let res1 = first_reserved_address();
        let res2 = last_reserved_address();

        // Create rejects unregistered contract destination.
        for (pt, lock) in [
            (POINT_TYPE_ED25519, user1.public.to_vec()),
            (POINT_TYPE_SECP256K1_POINT, point_of(&point_scalar(7))),
        ] {
            let param = CreatePtlcParam {
                expiration_time: 1_000_000_000,
                point_type: pt,
                point_lock: lock,
                destination: unreg,
            };
            assert_vm_err(check_ptlc(&param), Some(VmError::InvalidDestination));
        }

        // ProxyUnlock rejects unpayable destinations.
        let proxy = ProxyUnlockPtlcMethod {
            method_name: PROXY_UNLOCK_PTLC_METHOD_NAME,
        };
        let id = Hash::new(b"unpayable");
        let params = ProtocolParams::alphanet();
        for (dest, want) in [
            (user1.address, None),
            (ZERO_ADDRESS, Some(VmError::InvalidDestination)),
            (PTLC_CONTRACT, Some(VmError::InvalidDestination)),
            (unreg, Some(VmError::InvalidDestination)),
            (res1, Some(VmError::InvalidDestination)),
            (res2, Some(VmError::InvalidDestination)),
        ] {
            let mut blk = AccountBlock {
                amount: BigInt::ZERO,
                data: ProxyUnlockPtlcParam {
                    id,
                    destination: dest,
                    signature: vec![1u8; 64],
                }
                .pack()
                .unwrap(),
                ..Default::default()
            };
            assert_vm_err(proxy.validate_send_block(&mut blk, &params), want);
        }

        // Wildcard lock does not pay unpayable destinations, entry survives and can still be opened.
        let chain_id = 100u64;
        for (i, dest) in [ZERO_ADDRESS, PTLC_CONTRACT, unreg, res1, res2]
            .into_iter()
            .enumerate()
        {
            let entry_id = Hash::new(format!("wildcard-{i}").as_bytes());
            let ctx = TestPtlcContext::new(chain_id, 100);
            let info = PtlcInfo {
                id: entry_id,
                time_locked: user1.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: BigInt::from(1),
                expiration_time: 200,
                point_type: POINT_TYPE_ED25519,
                point_lock: user1.public.to_vec(),
                destination: ZERO_ADDRESS,
            };
            info.save(&*ctx.storage()).unwrap();

            let sig = user1.sign(&definition::get_ptlc_unlock_message(
                chain_id,
                info.point_type,
                entry_id,
                dest,
            ));
            assert_vm_err(
                verify_ptlc_witness(&info, chain_id, entry_id, dest, &sig),
                None,
            );
            let caller = AccountBlock {
                address: user1.address,
                ..Default::default()
            };
            assert_vm_err(
                unlock_ptlc(&ctx, &caller, entry_id, dest, &sig),
                Some(VmError::InvalidDestination),
            );
            assert!(definition::get_ptlc_info(&*ctx.storage(), entry_id).is_ok());

            let paid_sig = user1.sign(&definition::get_ptlc_unlock_message(
                chain_id,
                info.point_type,
                entry_id,
                user1.address,
            ));
            let blocks = unlock_ptlc(&ctx, &caller, entry_id, user1.address, &paid_sig).unwrap();
            assert_eq!(blocks.len(), 1);
        }
    }

    // === ptlc_reclaim_test.go ports ===

    fn reclaim_test_terms(creator: Address, user1: &KeyPair) -> PtlcInfo {
        PtlcInfo {
            id: Hash::ZERO,
            time_locked: creator,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: BigInt::from(7),
            expiration_time: RECLAIM_TEST_EXPIRATION,
            point_type: POINT_TYPE_ED25519,
            point_lock: user1.public.to_vec(),
            destination: ZERO_ADDRESS,
        }
    }

    fn create_reclaim_locked_with_terms(
        ctx: &mut TestPtlcContext,
        name: &str,
        terms: &PtlcInfo,
        reclaim_point_type: u8,
        reclaim_point_lock: &[u8],
    ) -> PtlcInfo {
        let id = Hash::new(name.as_bytes());
        let mut send_block = AccountBlock {
            address: terms.time_locked,
            hash: id,
            token_standard: terms.token_standard,
            amount: terms.amount.clone(),
            data: CreateWithReclaimLockPtlcParam {
                expiration_time: terms.expiration_time,
                point_type: terms.point_type,
                point_lock: terms.point_lock.clone(),
                destination: terms.destination,
                reclaim_point_type,
                reclaim_point_lock: reclaim_point_lock.to_vec(),
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        let blocks = CreateWithReclaimLockPtlcMethod {
            method_name: CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME,
        }
        .receive_block(ctx, &mut send_block)
        .unwrap();
        assert!(blocks.is_empty());
        definition::get_ptlc_info(&*ctx.storage(), id).unwrap()
    }

    fn call_reclaim_with_sig(
        ctx: &mut TestPtlcContext,
        caller: Address,
        id: Hash,
        signature: &[u8],
    ) -> VmResult<Vec<AccountBlock>> {
        let mut blk = AccountBlock {
            address: caller,
            amount: BigInt::ZERO,
            data: ReclaimWithSignaturePtlcParam {
                id,
                signature: signature.to_vec(),
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        ReclaimWithSignaturePtlcMethod {
            method_name: RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME,
        }
        .receive_block(ctx, &mut blk)
    }

    fn call_plain_reclaim(
        ctx: &mut TestPtlcContext,
        caller: Address,
        id: Hash,
    ) -> VmResult<Vec<AccountBlock>> {
        let mut blk = AccountBlock {
            address: caller,
            amount: BigInt::ZERO,
            data: ABI_PTLC.pack_method_panic(RECLAIM_PTLC_METHOD_NAME, &[id.into()]),
            ..Default::default()
        };
        ReclaimPtlcMethod {
            method_name: RECLAIM_PTLC_METHOD_NAME,
        }
        .receive_block(ctx, &mut blk)
    }

    fn sign_reclaim_ed25519(key: &KeyPair, chain: u64, entry: &PtlcInfo) -> [u8; 64] {
        key.sign(&definition::get_ptlc_reclaim_message(
            chain,
            POINT_TYPE_ED25519,
            entry,
        ))
    }

    fn expect_entry_gone(ctx: &TestPtlcContext, id: Hash) {
        assert!(matches!(
            definition::get_ptlc_info(&*ctx.storage(), id),
            Err(DefinitionError::Vm(VmError::DataNonExistent))
        ));
        assert!(matches!(
            definition::get_ptlc_reclaim_lock(&*ctx.storage(), id),
            Err(DefinitionError::Vm(VmError::DataNonExistent))
        ));
    }

    #[test]
    fn ptlc_reclaim_lock_rules_and_send_validation() {
        let user1 = user_key(1);
        let reclaim_key = user_key(2);
        let (_, bip340_lock) = bip340_keypair(3);
        let identity = hex::decode(ED25519_SMALL_ORDER_LOCKS[0].1).unwrap();

        assert_vm_err(
            check_reclaim_lock(POINT_TYPE_ED25519, &reclaim_key.public),
            None,
        );
        assert_vm_err(check_reclaim_lock(POINT_TYPE_BIP340, &bip340_lock), None);
        assert_vm_err(
            check_reclaim_lock(POINT_TYPE_SECP256K1_POINT, &point_of(&point_scalar(7))),
            Some(VmError::InvalidPointType),
        );
        assert_vm_err(
            check_reclaim_lock(3, &reclaim_key.public),
            Some(VmError::InvalidPointType),
        );
        assert_vm_err(
            check_reclaim_lock(255, &reclaim_key.public),
            Some(VmError::InvalidPointType),
        );

        for (_, encoded) in ED25519_SMALL_ORDER_LOCKS {
            assert_vm_err(
                check_reclaim_lock(POINT_TYPE_ED25519, &hex::decode(encoded).unwrap()),
                Some(VmError::InvalidPointLock),
            );
        }
        assert_vm_err(
            check_reclaim_lock(POINT_TYPE_ED25519, &[0x02u8; 32]),
            Some(VmError::InvalidPointLock),
        );
        assert_vm_err(
            check_reclaim_lock(POINT_TYPE_BIP340, &off_curve_x()[1..]),
            Some(VmError::InvalidPointLock),
        );
        assert_vm_err(
            check_reclaim_lock(POINT_TYPE_BIP340, &[0xffu8; 32]),
            Some(VmError::InvalidPointLock),
        );

        for pt in [POINT_TYPE_ED25519, POINT_TYPE_BIP340] {
            for sz in [0usize, 1, 31, 33, 64] {
                assert_vm_err(
                    check_reclaim_lock(pt, &vec![9u8; sz]),
                    Some(VmError::InvalidPointLock),
                );
            }
        }

        // ValidateSendBlock on CreateWithReclaimLock and ReclaimWithSignature + plasma prices.
        let create_rl = CreateWithReclaimLockPtlcMethod {
            method_name: CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME,
        };
        let reclaim_sig = ReclaimWithSignaturePtlcMethod {
            method_name: RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME,
        };
        let pt_table = PlasmaTable {
            tx_plasma: 1,
            tx_data_plasma: 1,
            embedded_simple: 11,
            embedded_w_withdraw: 22,
            embedded_w_double_withdraw: 33,
        };
        assert_eq!(create_rl.get_plasma(&pt_table).unwrap(), 11);
        assert_eq!(reclaim_sig.get_plasma(&pt_table).unwrap(), 22);

        let params = ProtocolParams::alphanet();
        let mut ok_create = AccountBlock {
            amount: BigInt::from(1),
            token_standard: ZNN_TOKEN_STANDARD,
            data: CreateWithReclaimLockPtlcParam {
                expiration_time: 1000,
                point_type: POINT_TYPE_ED25519,
                point_lock: user1.public.to_vec(),
                destination: ZERO_ADDRESS,
                reclaim_point_type: POINT_TYPE_ED25519,
                reclaim_point_lock: reclaim_key.public.to_vec(),
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        assert_vm_err(create_rl.validate_send_block(&mut ok_create, &params), None);

        let mut bad_create = AccountBlock {
            amount: BigInt::from(1),
            token_standard: ZNN_TOKEN_STANDARD,
            data: CreateWithReclaimLockPtlcParam {
                expiration_time: 1000,
                point_type: POINT_TYPE_ED25519,
                point_lock: user1.public.to_vec(),
                destination: ZERO_ADDRESS,
                reclaim_point_type: POINT_TYPE_ED25519,
                reclaim_point_lock: identity,
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        assert_vm_err(
            create_rl.validate_send_block(&mut bad_create, &params),
            Some(VmError::InvalidPointLock),
        );

        let id = Hash::new(b"reclaim-send");
        for (size, want) in [
            (0usize, Some(VmError::InvalidPointSignature)),
            (32, Some(VmError::InvalidPointSignature)),
            (63, Some(VmError::InvalidPointSignature)),
            (64, None),
            (65, Some(VmError::InvalidPointSignature)),
        ] {
            let mut blk = AccountBlock {
                amount: BigInt::ZERO,
                data: ReclaimWithSignaturePtlcParam {
                    id,
                    signature: vec![1u8; size],
                }
                .pack()
                .unwrap(),
                ..Default::default()
            };
            assert_vm_err(reclaim_sig.validate_send_block(&mut blk, &params), want);
        }

        // Check ReclaimSignatureSize fits every reclaim point type (Ed25519 & BIP-340).
        let mut count = 0;
        for pt in 0u8..=255 {
            if is_reclaim_point_type(pt) {
                count += 1;
                assert_eq!(
                    definition::point_type_witness_size(pt).unwrap() as usize,
                    PTLC_RECLAIM_SIGNATURE_SIZE
                );
            }
        }
        assert_eq!(count, 2);
    }

    #[test]
    fn ptlc_reclaim_with_signature_ed25519_and_bip340() {
        let user1 = user_key(1);
        let reclaim_key = user_key(2);
        let other_reclaim_key = user_key(3);
        let reclaim_caller = user_key(4);

        let mut ctx = TestPtlcContext::new(RECLAIM_TEST_CHAIN, RECLAIM_TEST_CREATE_TIME);
        let terms = reclaim_test_terms(user1.address, &user1);
        let valid = sign_reclaim_ed25519(&reclaim_key, RECLAIM_TEST_CHAIN, &terms);

        let entry = create_reclaim_locked_with_terms(
            &mut ctx,
            "reclaim-with-signature",
            &terms,
            POINT_TYPE_ED25519,
            &reclaim_key.public,
        );
        let id = entry.id;
        assert_eq!(
            definition::get_ptlc_reclaim_message(RECLAIM_TEST_CHAIN, POINT_TYPE_ED25519, &entry),
            definition::get_ptlc_reclaim_message(RECLAIM_TEST_CHAIN, POINT_TYPE_ED25519, &terms)
        );
        assert_eq!(
            ptlc_reclaim_message_for_contract(
                RECLAIM_TEST_CHAIN,
                PTLC_CONTRACT,
                POINT_TYPE_ED25519,
                &entry
            ),
            definition::get_ptlc_reclaim_message(RECLAIM_TEST_CHAIN, POINT_TYPE_ED25519, &entry)
        );

        let mut other_terms = terms.clone();
        other_terms.amount = BigInt::from(8);
        let other_id = create_reclaim_locked_with_terms(
            &mut ctx,
            "reclaim-with-signature-other",
            &other_terms,
            POINT_TYPE_ED25519,
            &reclaim_key.public,
        )
        .id;
        let same_terms_id = create_reclaim_locked_with_terms(
            &mut ctx,
            "reclaim-with-signature-same-terms",
            &terms,
            POINT_TYPE_ED25519,
            &reclaim_key.public,
        )
        .id;

        // Before expiration -> ReclaimNotDue.
        assert_vm_err(
            call_reclaim_with_sig(&mut ctx, user1.address, id, &valid),
            Some(VmError::ReclaimNotDue),
        );
        ctx.set_time(RECLAIM_TEST_EXPIRATION - 1);
        assert_vm_err(
            call_reclaim_with_sig(&mut ctx, user1.address, id, &valid),
            Some(VmError::ReclaimNotDue),
        );

        // At expiration -> check wrong signatures, permissions, plain reclaim, expired unlock.
        ctx.set_time(RECLAIM_TEST_EXPIRATION);

        let mut wrong_sigs: Vec<Vec<u8>> = vec![
            vec![0u8; 64],
            sign_reclaim_ed25519(&other_reclaim_key, RECLAIM_TEST_CHAIN, &entry).to_vec(),
            sign_reclaim_ed25519(&user1, RECLAIM_TEST_CHAIN, &entry).to_vec(),
            sign_reclaim_ed25519(&reclaim_key, RECLAIM_TEST_CHAIN + 1, &entry).to_vec(),
            sign_reclaim_ed25519(&reclaim_key, RECLAIM_TEST_CHAIN, &other_terms).to_vec(),
            reclaim_key
                .sign(&definition::get_ptlc_reclaim_message(
                    RECLAIM_TEST_CHAIN,
                    POINT_TYPE_BIP340,
                    &entry,
                ))
                .to_vec(),
            reclaim_key
                .sign(&definition::get_ptlc_unlock_message(
                    RECLAIM_TEST_CHAIN,
                    POINT_TYPE_ED25519,
                    id,
                    user1.address,
                ))
                .to_vec(),
            reclaim_key
                .sign(&ptlc_reclaim_message_for_contract(
                    RECLAIM_TEST_CHAIN,
                    HTLC_CONTRACT,
                    POINT_TYPE_ED25519,
                    &entry,
                ))
                .to_vec(),
        ];
        // Also mutate each term field.
        let mut e_token = entry.clone();
        e_token.token_standard = QSR_TOKEN_STANDARD;
        wrong_sigs.push(sign_reclaim_ed25519(&reclaim_key, RECLAIM_TEST_CHAIN, &e_token).to_vec());
        let mut e_exp = entry.clone();
        e_exp.expiration_time += 1;
        wrong_sigs.push(sign_reclaim_ed25519(&reclaim_key, RECLAIM_TEST_CHAIN, &e_exp).to_vec());

        for sig in wrong_sigs {
            assert_vm_err(
                call_reclaim_with_sig(&mut ctx, user1.address, id, &sig),
                Some(VmError::InvalidPointSignature),
            );
        }

        assert_vm_err(
            call_reclaim_with_sig(&mut ctx, reclaim_caller.address, id, &valid),
            Some(VmError::PermissionDenied),
        );
        assert_vm_err(
            call_plain_reclaim(&mut ctx, user1.address, id),
            Some(VmError::ReclaimSignatureRequired),
        );
        assert_vm_err(
            call_plain_reclaim(&mut ctx, reclaim_caller.address, id),
            Some(VmError::PermissionDenied),
        );

        let blocks = call_reclaim_with_sig(&mut ctx, user1.address, id, &valid).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].to_address, user1.address);
        assert_eq!(blocks[0].amount, BigInt::from(7));
        expect_entry_gone(&ctx, id);

        assert_vm_err(
            call_reclaim_with_sig(&mut ctx, user1.address, id, &valid),
            Some(VmError::DataNonExistent),
        );
        assert_vm_err(
            call_reclaim_with_sig(&mut ctx, user1.address, other_id, &valid),
            Some(VmError::InvalidPointSignature),
        );
        let blocks_other = call_reclaim_with_sig(
            &mut ctx,
            user1.address,
            other_id,
            &sign_reclaim_ed25519(&reclaim_key, RECLAIM_TEST_CHAIN, &other_terms),
        )
        .unwrap();
        assert_eq!(blocks_other[0].amount, BigInt::from(8));
        expect_entry_gone(&ctx, other_id);

        let blocks_same =
            call_reclaim_with_sig(&mut ctx, user1.address, same_terms_id, &valid).unwrap();
        assert_eq!(blocks_same[0].amount, BigInt::from(7));
        expect_entry_gone(&ctx, same_terms_id);

        // BIP-340 reclaim with signature.
        let (bip_sk, bip_pk) = bip340_keypair(5);
        let mut ctx_bip = TestPtlcContext::new(RECLAIM_TEST_CHAIN, RECLAIM_TEST_CREATE_TIME);
        let bip_sig = schnorr_sign_raw(
            &bip_sk,
            &definition::get_ptlc_reclaim_message(RECLAIM_TEST_CHAIN, POINT_TYPE_BIP340, &terms),
            &[0u8; 32],
        );
        let bip_entry = create_reclaim_locked_with_terms(
            &mut ctx_bip,
            "reclaim-bip340",
            &terms,
            POINT_TYPE_BIP340,
            &bip_pk,
        );
        ctx_bip.set_time(RECLAIM_TEST_EXPIRATION);

        let wrong_type_sig = schnorr_sign_raw(
            &bip_sk,
            &definition::get_ptlc_reclaim_message(
                RECLAIM_TEST_CHAIN,
                POINT_TYPE_ED25519,
                &bip_entry,
            ),
            &[0u8; 32],
        );
        assert_vm_err(
            call_reclaim_with_sig(&mut ctx_bip, user1.address, bip_entry.id, &wrong_type_sig),
            Some(VmError::InvalidPointSignature),
        );
        let paid =
            call_reclaim_with_sig(&mut ctx_bip, user1.address, bip_entry.id, &bip_sig).unwrap();
        assert_eq!(paid.len(), 1);
        assert_eq!(paid[0].amount, BigInt::from(7));
        expect_entry_gone(&ctx_bip, bip_entry.id);
    }

    #[test]
    fn ptlc_unlock_deletes_reclaim_lock_and_without_lock_writes_nothing_extra() {
        let user1 = user_key(1);
        let reclaim_key = user_key(2);
        let reclaim_caller = user_key(4);

        // Unlock deletes reclaim lock.
        let mut ctx = TestPtlcContext::new(RECLAIM_TEST_CHAIN, RECLAIM_TEST_CREATE_TIME);
        let terms = reclaim_test_terms(user1.address, &user1);
        let entry = create_reclaim_locked_with_terms(
            &mut ctx,
            "unlock-deletes-reclaim-lock",
            &terms,
            POINT_TYPE_ED25519,
            &reclaim_key.public,
        );
        ctx.set_time(RECLAIM_TEST_EXPIRATION - 1);
        let unlock_sig = user1.sign(&definition::get_ptlc_unlock_message(
            RECLAIM_TEST_CHAIN,
            POINT_TYPE_ED25519,
            entry.id,
            reclaim_caller.address,
        ));
        let mut u_blk = AccountBlock {
            address: reclaim_caller.address,
            amount: BigInt::ZERO,
            data: UnlockPtlcParam {
                id: entry.id,
                signature: unlock_sig.to_vec(),
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        let paid = UnlockPtlcMethod {
            method_name: UNLOCK_PTLC_METHOD_NAME,
        }
        .receive_block(&mut ctx, &mut u_blk)
        .unwrap();
        assert_eq!(paid[0].to_address, reclaim_caller.address);
        expect_entry_gone(&ctx, entry.id);

        // Unlock without reclaim lock writes exact same patch as deleting PtlcInfo alone.
        let id = Hash::new(b"unlock-no-reclaim-lock");
        let info = PtlcInfo {
            id,
            time_locked: user1.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: BigInt::from(1),
            expiration_time: RECLAIM_TEST_EXPIRATION,
            point_type: POINT_TYPE_ED25519,
            point_lock: user1.public.to_vec(),
            destination: ZERO_ADDRESS,
        };
        let ctx_u = TestPtlcContext::new(RECLAIM_TEST_CHAIN, RECLAIM_TEST_CREATE_TIME);
        info.save(&*ctx_u.storage()).unwrap();
        let sig = user1.sign(&definition::get_ptlc_unlock_message(
            RECLAIM_TEST_CHAIN,
            POINT_TYPE_ED25519,
            id,
            user1.address,
        ));
        unlock_ptlc(
            &ctx_u,
            &AccountBlock {
                address: user1.address,
                ..Default::default()
            },
            id,
            user1.address,
            &sig,
        )
        .unwrap();
        let after = ctx_u.storage().changes().unwrap();

        let reference = TestPtlcContext::new(RECLAIM_TEST_CHAIN, RECLAIM_TEST_CREATE_TIME);
        info.save(&*reference.storage()).unwrap();
        info.delete(&*reference.storage()).unwrap();
        let expected = reference.storage().changes().unwrap();
        assert_eq!(after.dump(), expected.dump());

        // Plain ReclaimWithSignature on an entry without a reclaim lock returns ErrNoReclaimLock.
        let mut ctx_no_rl = TestPtlcContext::new(RECLAIM_TEST_CHAIN, RECLAIM_TEST_EXPIRATION);
        info.save(&*ctx_no_rl.storage()).unwrap();
        assert_vm_err(
            call_reclaim_with_sig(
                &mut ctx_no_rl,
                user1.address,
                id,
                &sign_reclaim_ed25519(&user1, RECLAIM_TEST_CHAIN, &info),
            ),
            Some(VmError::NoReclaimLock),
        );
    }

    #[test]
    fn ptlc_create_with_reclaim_lock_expiration_boundary() {
        let user1 = user_key(1);
        let reclaim_key = user_key(2);
        let method = CreateWithReclaimLockPtlcMethod {
            method_name: CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME,
        };
        for (name, now, expiration, want) in [
            ("before expiration", 100i64, 101i64, None),
            (
                "at expiration",
                100,
                100,
                Some(VmError::InvalidExpirationTime),
            ),
            (
                "after expiration",
                100,
                99,
                Some(VmError::InvalidExpirationTime),
            ),
        ] {
            let mut ctx = TestPtlcContext::new(RECLAIM_TEST_CHAIN, now);
            let id = Hash::new(name.as_bytes());
            let mut send_block = AccountBlock {
                address: user1.address,
                hash: id,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: BigInt::from(1),
                data: CreateWithReclaimLockPtlcParam {
                    expiration_time: expiration,
                    point_type: POINT_TYPE_ED25519,
                    point_lock: user1.public.to_vec(),
                    destination: ZERO_ADDRESS,
                    reclaim_point_type: POINT_TYPE_ED25519,
                    reclaim_point_lock: reclaim_key.public.to_vec(),
                }
                .pack()
                .unwrap(),
                ..Default::default()
            };
            let res = method.receive_block(&mut ctx, &mut send_block);
            if want.is_none() {
                assert!(res.unwrap().is_empty());
                assert!(definition::get_ptlc_info(&*ctx.storage(), id).is_ok());
                assert!(definition::get_ptlc_reclaim_lock(&*ctx.storage(), id).is_ok());
            } else {
                assert_vm_err(res, want);
                expect_entry_gone(&ctx, id);
            }
        }
    }

    #[test]
    fn ptlc_reclaim_and_unlock_in_one_momentum() {
        let user1 = user_key(1);
        let reclaim_key = user_key(2);
        let reclaim_caller = user_key(4);

        for is_proxy in [false, true] {
            for now in [RECLAIM_TEST_EXPIRATION - 1, RECLAIM_TEST_EXPIRATION] {
                for reclaim_first in [true, false] {
                    let name = format!("proxy={is_proxy},now={now},reclaim_first={reclaim_first}");
                    let mut ctx =
                        TestPtlcContext::new(RECLAIM_TEST_CHAIN, RECLAIM_TEST_CREATE_TIME);
                    let terms = reclaim_test_terms(user1.address, &user1);
                    let entry = create_reclaim_locked_with_terms(
                        &mut ctx,
                        &name,
                        &terms,
                        POINT_TYPE_ED25519,
                        &reclaim_key.public,
                    );
                    ctx.set_time(now);

                    let reclaim_sig =
                        sign_reclaim_ed25519(&reclaim_key, RECLAIM_TEST_CHAIN, &entry);
                    let unlock_sig = user1.sign(&definition::get_ptlc_unlock_message(
                        RECLAIM_TEST_CHAIN,
                        POINT_TYPE_ED25519,
                        entry.id,
                        reclaim_caller.address,
                    ));

                    let do_reclaim = |ctx: &mut TestPtlcContext| {
                        call_reclaim_with_sig(ctx, user1.address, entry.id, &reclaim_sig)
                    };
                    let do_claim = |ctx: &mut TestPtlcContext| {
                        if is_proxy {
                            let mut blk = AccountBlock {
                                address: user1.address,
                                amount: BigInt::ZERO,
                                data: ProxyUnlockPtlcParam {
                                    id: entry.id,
                                    destination: reclaim_caller.address,
                                    signature: unlock_sig.to_vec(),
                                }
                                .pack()
                                .unwrap(),
                                ..Default::default()
                            };
                            ProxyUnlockPtlcMethod {
                                method_name: PROXY_UNLOCK_PTLC_METHOD_NAME,
                            }
                            .receive_block(ctx, &mut blk)
                        } else {
                            let mut blk = AccountBlock {
                                address: reclaim_caller.address,
                                amount: BigInt::ZERO,
                                data: UnlockPtlcParam {
                                    id: entry.id,
                                    signature: unlock_sig.to_vec(),
                                }
                                .pack()
                                .unwrap(),
                                ..Default::default()
                            };
                            UnlockPtlcMethod {
                                method_name: UNLOCK_PTLC_METHOD_NAME,
                            }
                            .receive_block(ctx, &mut blk)
                        }
                    };

                    let mut paid = Vec::new();
                    let results = if reclaim_first {
                        [do_reclaim(&mut ctx), do_claim(&mut ctx)]
                    } else {
                        [do_claim(&mut ctx), do_reclaim(&mut ctx)]
                    };
                    for blocks in results.into_iter().flatten() {
                        paid.extend(blocks);
                    }

                    assert_eq!(paid.len(), 1);
                    assert_eq!(paid[0].amount, BigInt::from(7));
                    if now < RECLAIM_TEST_EXPIRATION {
                        assert_eq!(paid[0].to_address, reclaim_caller.address);
                    } else {
                        assert_eq!(paid[0].to_address, user1.address);
                    }
                    expect_entry_gone(&ctx, entry.id);
                }
            }
        }
    }

    #[test]
    fn ptlc_same_key_locks_claim_and_reclaim() {
        let user1 = user_key(1);
        let reclaim_key = user_key(2);
        let reclaim_caller = user_key(4);
        let (bip_sk, bip_pk) = bip340_keypair(7);

        type SignFn = Box<dyn Fn(&[u8; 32]) -> Vec<u8>>;
        let cases: Vec<(u8, Vec<u8>, SignFn)> = vec![
            (
                POINT_TYPE_ED25519,
                reclaim_key.public.to_vec(),
                Box::new({
                    let rk = user_key(2);
                    move |msg: &[u8; 32]| rk.sign(msg).to_vec()
                }),
            ),
            (
                POINT_TYPE_BIP340,
                bip_pk.to_vec(),
                Box::new(move |msg: &[u8; 32]| schnorr_sign_raw(&bip_sk, msg, &[0u8; 32])),
            ),
        ];

        for (point_type, public, sign) in cases {
            let mut ctx = TestPtlcContext::new(RECLAIM_TEST_CHAIN, RECLAIM_TEST_CREATE_TIME);
            let mut terms = reclaim_test_terms(user1.address, &user1);
            terms.point_type = point_type;
            terms.point_lock = public.clone();

            let entry = create_reclaim_locked_with_terms(
                &mut ctx,
                &format!("same-key-{point_type}"),
                &terms,
                point_type,
                &public,
            );
            let claimed = create_reclaim_locked_with_terms(
                &mut ctx,
                &format!("same-key-claimed-{point_type}"),
                &terms,
                point_type,
                &public,
            );
            let reclaim_sig = sign(&definition::get_ptlc_reclaim_message(
                RECLAIM_TEST_CHAIN,
                point_type,
                &entry,
            ));

            ctx.set_time(RECLAIM_TEST_EXPIRATION - 1);
            // Reclaim signature rejected as unlock and proxy unlock witness.
            let mut u_blk = AccountBlock {
                address: reclaim_caller.address,
                amount: BigInt::ZERO,
                data: UnlockPtlcParam {
                    id: entry.id,
                    signature: reclaim_sig.clone(),
                }
                .pack()
                .unwrap(),
                ..Default::default()
            };
            assert_vm_err(
                UnlockPtlcMethod {
                    method_name: UNLOCK_PTLC_METHOD_NAME,
                }
                .receive_block(&mut ctx, &mut u_blk),
                Some(VmError::InvalidPointSignature),
            );
            let mut p_blk = AccountBlock {
                address: user1.address,
                amount: BigInt::ZERO,
                data: ProxyUnlockPtlcParam {
                    id: entry.id,
                    destination: reclaim_caller.address,
                    signature: reclaim_sig.clone(),
                }
                .pack()
                .unwrap(),
                ..Default::default()
            };
            assert_vm_err(
                ProxyUnlockPtlcMethod {
                    method_name: PROXY_UNLOCK_PTLC_METHOD_NAME,
                }
                .receive_block(&mut ctx, &mut p_blk),
                Some(VmError::InvalidPointSignature),
            );

            // Unlock witness on `claimed` succeeds.
            let unlock_sig = sign(&definition::get_ptlc_unlock_message(
                RECLAIM_TEST_CHAIN,
                point_type,
                claimed.id,
                reclaim_caller.address,
            ));
            let mut claim_blk = AccountBlock {
                address: reclaim_caller.address,
                amount: BigInt::ZERO,
                data: UnlockPtlcParam {
                    id: claimed.id,
                    signature: unlock_sig,
                }
                .pack()
                .unwrap(),
                ..Default::default()
            };
            let paid = UnlockPtlcMethod {
                method_name: UNLOCK_PTLC_METHOD_NAME,
            }
            .receive_block(&mut ctx, &mut claim_blk)
            .unwrap();
            assert_eq!(paid.len(), 1);
            assert_eq!(paid[0].to_address, reclaim_caller.address);
            assert_eq!(paid[0].amount, BigInt::from(7));

            // At expiration: unlock signatures rejected as reclaim signatures; reclaim_sig succeeds.
            ctx.set_time(RECLAIM_TEST_EXPIRATION);
            for dest in [user1.address, reclaim_caller.address] {
                let u_sig = sign(&definition::get_ptlc_unlock_message(
                    RECLAIM_TEST_CHAIN,
                    point_type,
                    entry.id,
                    dest,
                ));
                assert_vm_err(
                    call_reclaim_with_sig(&mut ctx, user1.address, entry.id, &u_sig),
                    Some(VmError::InvalidPointSignature),
                );
            }
            let reclaimed =
                call_reclaim_with_sig(&mut ctx, user1.address, entry.id, &reclaim_sig).unwrap();
            assert_eq!(reclaimed.len(), 1);
            assert_eq!(reclaimed[0].to_address, user1.address);
            assert_eq!(reclaimed[0].amount, BigInt::from(7));
            expect_entry_gone(&ctx, entry.id);
        }
    }
}
