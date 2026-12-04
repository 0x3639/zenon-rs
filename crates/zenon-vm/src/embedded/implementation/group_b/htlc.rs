//! HTLC embedded-contract implementation (`Create`, `Reclaim`, `Unlock`, `DenyProxyUnlock`,
//! `AllowProxyUnlock`).
//!
//! 1:1 port of Go `vm/embedded/implementation/htlc.go` and `htlc_test.go`, including:
//! - `UnlockHtlcMethod::validate_send_block_dynamic_plasma` (`CheckUnlockPreimageLength`)
//! - All 4 Bend fault-injection hooks (`htlc-unlock-keeps-entry`, `htlc-expired-unlock-succeeds`,
//!   `htlc-reclaim-before-expiry`, `htlc-reclaim-by-anyone`) strictly gated behind
//!   `#[cfg(feature = "bend-faults")]`.

use zenon_abi::constants::{PlasmaTable, VmError, HTLC_PREIMAGE_MAX_LENGTH};
use zenon_abi::definition::{
    self, CreateHtlcParam, DefinitionError, HtlcInfo, HtlcProxyUnlockInfo, UnlockHtlcParam,
    ABI_HTLC, HASH_TYPE_SHA256, HASH_TYPE_SHA3,
};
use zenon_common::crypto::{hash_bytes, hash_sha256_bytes};
use zenon_common::encoding::hex::encode_hex;
use zenon_common::logs::targets;
use zenon_common::math::WireInt;
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{Address, Hash, HTLC_CONTRACT};
use zenon_common::zdebug;
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::bend_faults;
use crate::embedded::implementation::group_b::wire_int_to_i512;
use crate::embedded::{CalldataCheck, EmbeddedMethod};
use crate::error::{ExecError, ExecResult};
use crate::vm_context::{AccountExecCtx, EmbeddedVmCtx};

/// Reports whether `address` accepts proxy unlocks (`implementation.GetHtlcProxyUnlockStatus`):
/// its stored `HtlcProxyUnlockInfo` if present, or `true` by default.
pub fn get_htlc_proxy_unlock_status(
    ctx: &(impl AccountExecCtx + ?Sized),
    address: Address,
) -> ExecResult<bool> {
    match definition::get_htlc_proxy_unlock_info(&ctx.storage(), address) {
        Ok(info) => Ok(info.allowed),
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(true),
        Err(err) => Err(ExecError::from_dwe_def(err)),
    }
}

pub(crate) fn check_htlc(param: &CreateHtlcParam) -> ExecResult<()> {
    if param.hash_type != HASH_TYPE_SHA3 && param.hash_type != HASH_TYPE_SHA256 {
        return Err(VmError::InvalidHashType.into());
    }

    let expected_size = definition::hash_type_digest_size(param.hash_type)
        .ok_or(VmError::InvalidHashType)? as usize;
    if param.hash_lock.len() != expected_size {
        return Err(VmError::InvalidHashDigest.into());
    }

    Ok(())
}

/// Dynamic-Plasma-spork send rule for HTLC `Unlock` (`implementation.CheckUnlockPreimageLength`):
/// rejects preimages longer than `HTLC_PREIMAGE_MAX_LENGTH` (255 bytes).
pub fn check_unlock_preimage_length(param: &UnlockHtlcParam) -> ExecResult<()> {
    if param.preimage.len() > HTLC_PREIMAGE_MAX_LENGTH {
        return Err(VmError::InvalidPreimage.into());
    }
    Ok(())
}

/// `Create` embedded method (`implementation.CreateHtlcMethod`): locks sent tokens in a new
/// hashed-timelock entry keyed by the send block's hash.
#[derive(Debug, Clone, Copy)]
pub struct CreateHtlcMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for CreateHtlcMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = CreateHtlcParam::unpack(&block.data).map_err(|_| VmError::UnpackError)?;
        check_htlc(&param)?;

        if !block.amount.is_positive() {
            zdebug!(target: targets::EMBEDDED, &format!("invalid create - cannot create zero amount: contract=htlc address={}", block.address));
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = param.pack().map_err(ExecError::from_dwe_def)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        if let Err(err) = self.validate_send_block(send_block, ctx.params()) {
            zdebug!(target: targets::EMBEDDED, &format!("invalid create - syntactic validation failed: contract=htlc address={} reason={}", send_block.address, err));
            return Err(err);
        }

        let param = CreateHtlcParam::unpack(&send_block.data).map_err(ExecError::from_dwe_def)?;
        let momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
        let now = system_time_to_unix_secs(momentum.timestamp_time());

        if now >= param.expiration_time {
            zdebug!(target: targets::EMBEDDED, &format!("invalid create - cannot create already expired: contract=htlc address={} time={} expiration_time={}", send_block.address, now, param.expiration_time));
            return Err(VmError::InvalidExpirationTime.into());
        }

        let htlc_info = HtlcInfo {
            id: send_block.hash,
            time_locked: send_block.address,
            hash_locked: param.hash_locked,
            token_standard: send_block.token_standard,
            amount: wire_int_to_i512(&send_block.amount)?,
            expiration_time: param.expiration_time,
            hash_type: param.hash_type,
            key_max_size: param.key_max_size,
            hash_lock: param.hash_lock,
        };

        htlc_info
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        zdebug!(target: targets::EMBEDDED, &format!("created: contract=htlc htlc_info={}", htlc_info));
        Ok(Vec::new())
    }
}

/// `Reclaim` embedded method (`implementation.ReclaimHtlcMethod`): returns an expired HTLC entry's
/// tokens to its time-locked creator.
#[derive(Debug, Clone, Copy)]
pub struct ReclaimHtlcMethod {
    pub method_name: &'static str,
}

impl ReclaimHtlcMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<Hash> {
        let mut vals = ABI_HTLC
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

impl EmbeddedMethod for ReclaimHtlcMethod {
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

        let packed = ABI_HTLC
            .pack_method(self.method_name, &[id.into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        if let Err(err) = self.validate_send_block(send_block, ctx.params()) {
            zdebug!(target: targets::EMBEDDED, &format!("invalid reclaim - syntactic validation failed: contract=htlc address={} reason={}", send_block.address, err));
            return Err(err);
        }

        let id = self
            .unpack(&send_block.data)
            .map_err(|err| ExecError::vm_panic(err.to_string()))?;
        let htlc_info = match definition::get_htlc_info(&ctx.storage(), id) {
            Ok(info) => info,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                zdebug!(target: targets::EMBEDDED, &format!("invalid reclaim - entry does not exist: contract=htlc id={} address={}", id, send_block.address));
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => return Err(ExecError::from_dwe_def(err)),
        };

        // Only timeLocked can reclaim.
        if htlc_info.time_locked != send_block.address
            && !bend_faults::is_fault_armed(bend_faults::HTLC_RECLAIM_BY_ANYONE)
        {
            zdebug!(target: targets::EMBEDDED, &format!("invalid reclaim - permission denied: contract=htlc id={} address={}", htlc_info.id, send_block.address));
            return Err(VmError::PermissionDenied.into());
        }

        let momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
        let now = system_time_to_unix_secs(momentum.timestamp_time());

        // Can only reclaim at or after expiration.
        if now < htlc_info.expiration_time
            && !bend_faults::is_fault_armed(bend_faults::HTLC_RECLAIM_BEFORE_EXPIRY)
        {
            zdebug!(target: targets::EMBEDDED, &format!("invalid reclaim - entry not expired: contract=htlc id={} address={} time={} expiration_time={}", htlc_info.id, send_block.address, now, htlc_info.expiration_time));
            return Err(VmError::ReclaimNotDue.into());
        }

        htlc_info
            .delete(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        zdebug!(target: targets::EMBEDDED, &format!("reclaimed: contract=htlc htlc_info={}", htlc_info));

        Ok(vec![AccountBlock {
            address: HTLC_CONTRACT,
            to_address: htlc_info.time_locked,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: WireInt::from_i512(htlc_info.amount),
            token_standard: htlc_info.token_standard,
            data: Vec::new(),
            ..Default::default()
        }])
    }
}

/// `Unlock` embedded method (`implementation.UnlockHtlcMethod`): pays out an unexpired HTLC entry
/// to its `hash_locked` address upon revealing a valid preimage.
#[derive(Debug, Clone, Copy)]
pub struct UnlockHtlcMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UnlockHtlcMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = UnlockHtlcParam::unpack(&block.data).map_err(|_| VmError::UnpackError)?;

        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = param.pack().map_err(ExecError::from_dwe_def)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn validate_send_block_dynamic_plasma(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<()> {
        let param = UnlockHtlcParam::unpack(&block.data).map_err(|_| VmError::UnpackError)?;
        check_unlock_preimage_length(&param)
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        if let Err(err) = self.validate_send_block(send_block, ctx.params()) {
            zdebug!(target: targets::EMBEDDED, &format!("invalid unlock - syntactic validation failed: contract=htlc address={} reason={}", send_block.address, err));
            return Err(err);
        }

        let param = UnlockHtlcParam::unpack(&send_block.data).map_err(ExecError::from_dwe_def)?;
        let htlc_info = match definition::get_htlc_info(&ctx.storage(), param.id) {
            Ok(info) => info,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                zdebug!(target: targets::EMBEDDED, &format!("invalid unlock - entry does not exist: contract=htlc id={} address={}", param.id, send_block.address));
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => return Err(ExecError::from_dwe_def(err)),
        };

        let allow_proxy_unlock = get_htlc_proxy_unlock_status(ctx, htlc_info.hash_locked)?;
        if !allow_proxy_unlock && send_block.address != htlc_info.hash_locked {
            zdebug!(target: targets::EMBEDDED, &format!("invalid unlock - permission denied: contract=htlc id={} address={}", htlc_info.id, send_block.address));
            return Err(VmError::PermissionDenied.into());
        }

        let momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
        let now = system_time_to_unix_secs(momentum.timestamp_time());

        // Can only unlock strictly before expiration time.
        if now >= htlc_info.expiration_time {
            zdebug!(target: targets::EMBEDDED, &format!("invalid unlock - entry is expired: contract=htlc id={} address={} time={} expiration_time={}", htlc_info.id, send_block.address, now, htlc_info.expiration_time));
            if bend_faults::is_fault_armed(bend_faults::HTLC_EXPIRED_UNLOCK_SUCCEEDS) {
                return Ok(Vec::new());
            }
            return Err(VmError::Expired.into());
        }

        if param.preimage.len() > htlc_info.key_max_size as usize {
            zdebug!(target: targets::EMBEDDED, &format!("invalid unlock - preimage size greater than entry KeyMaxSize: contract=htlc id={} address={} preimage_size={} max_size={}", htlc_info.id, send_block.address, param.preimage.len(), htlc_info.key_max_size));
            return Err(VmError::InvalidPreimage.into());
        }

        let hashed_preimage: Option<[u8; 32]> = match htlc_info.hash_type {
            HASH_TYPE_SHA3 => Some(hash_bytes(&param.preimage)),
            HASH_TYPE_SHA256 => Some(hash_sha256_bytes(&param.preimage)),
            _ => None,
        };

        let matched = hashed_preimage
            .as_ref()
            .is_some_and(|digest| digest.as_slice() == htlc_info.hash_lock.as_slice());
        if !matched {
            zdebug!(target: targets::EMBEDDED, &format!("invalid unlock - wrong preimage: contract=htlc id={} address={} preimage={}", htlc_info.id, send_block.address, encode_hex(&param.preimage)));
            return Err(VmError::InvalidPreimage.into());
        }

        if !bend_faults::is_fault_armed(bend_faults::HTLC_UNLOCK_KEEPS_ENTRY) {
            htlc_info
                .delete(&mut ctx.storage_mut())
                .map_err(ExecError::from_dwe_def)?;
        }
        zdebug!(target: targets::EMBEDDED, &format!("unlocked: contract=htlc htlc_info={} preimage={}", htlc_info, encode_hex(&param.preimage)));

        Ok(vec![AccountBlock {
            address: HTLC_CONTRACT,
            to_address: htlc_info.hash_locked,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: WireInt::from_i512(htlc_info.amount),
            token_standard: htlc_info.token_standard,
            data: Vec::new(),
            ..Default::default()
        }])
    }
}

/// `DenyProxyUnlock` embedded method (`implementation.DenyHtlcProxyUnlockMethod`): opts the
/// sender out of proxy unlocks.
#[derive(Debug, Clone, Copy)]
pub struct DenyHtlcProxyUnlockMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for DenyHtlcProxyUnlockMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_HTLC
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_HTLC
            .pack_method(self.method_name, &[])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        if let Err(err) = self.validate_send_block(send_block, ctx.params()) {
            zdebug!(target: targets::EMBEDDED, &format!("invalid deny proxy unlock - syntactic validation failed: contract=htlc address={} reason={}", send_block.address, err));
            return Err(err);
        }

        let info = HtlcProxyUnlockInfo {
            address: send_block.address,
            allowed: false,
        };
        info.save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        zdebug!(target: targets::EMBEDDED, &format!("deny proxy unlock: contract=htlc address={}", send_block.address));
        Ok(Vec::new())
    }
}

/// `AllowProxyUnlock` embedded method (`implementation.AllowHtlcProxyUnlockMethod`): explicitly
/// opts the sender into proxy unlocks.
#[derive(Debug, Clone, Copy)]
pub struct AllowHtlcProxyUnlockMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for AllowHtlcProxyUnlockMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_HTLC
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_HTLC
            .pack_method(self.method_name, &[])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        if let Err(err) = self.validate_send_block(send_block, ctx.params()) {
            zdebug!(target: targets::EMBEDDED, &format!("invalid allow proxy unlock - syntactic validation failed: contract=htlc address={} reason={}", send_block.address, err));
            return Err(err);
        }

        let info = HtlcProxyUnlockInfo {
            address: send_block.address,
            allowed: true,
        };
        info.save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        zdebug!(target: targets::EMBEDDED, &format!("allow proxy unlock: contract=htlc address={}", send_block.address));
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use zenon_abi::constants::ALPHANET_PLASMA_TABLE;
    use zenon_abi::definition::{
        ALLOW_HTLC_PROXY_UNLOCK_METHOD_NAME, CREATE_HTLC_METHOD_NAME,
        DENY_HTLC_PROXY_UNLOCK_METHOD_NAME, RECLAIM_HTLC_METHOD_NAME, UNLOCK_HTLC_METHOD_NAME,
    };
    use zenon_common::encoding::hex::decode_hex;
    use zenon_common::types::ZNN_TOKEN_STANDARD;

    use crate::embedded::implementation::group_b::test_helpers::GroupBTestHarness;
    use crate::embedded::SporkFlags;

    use super::*;

    fn default_htlc_param() -> CreateHtlcParam {
        CreateHtlcParam {
            hash_locked: HTLC_CONTRACT,
            expiration_time: 1_000_000_000,
            hash_type: HASH_TYPE_SHA3,
            key_max_size: 32,
            hash_lock: decode_hex(
                "b7845adcd41eec4e4fa1cc75a868014811b575942c6e4a72551bc01f63705634",
            )
            .unwrap(),
        }
    }

    /// 1:1 port of Go `htlc_test.go::TestHtlc_HashType`.
    #[test]
    fn htlc_hash_type() {
        let mut htlc = default_htlc_param();
        assert!(check_htlc(&htlc).is_ok());
        htlc.hash_type = HASH_TYPE_SHA256;
        assert!(check_htlc(&htlc).is_ok());
        htlc.hash_type = 2;
        assert!(check_htlc(&htlc)
            .unwrap_err()
            .is_vm_error(VmError::InvalidHashType));
    }

    /// 1:1 port of Go `htlc_test.go::TestHtlc_LockLength`.
    #[test]
    fn htlc_lock_length() {
        let mut htlc = default_htlc_param();
        htlc.hash_lock = htlc.hash_lock[1..].to_vec();
        assert!(check_htlc(&htlc)
            .unwrap_err()
            .is_vm_error(VmError::InvalidHashDigest));
        htlc.hash_type = HASH_TYPE_SHA256;
        assert!(check_htlc(&htlc)
            .unwrap_err()
            .is_vm_error(VmError::InvalidHashDigest));
    }

    #[test]
    fn htlc_unlock_dynamic_plasma_preimage_length_check() {
        let unlock = UnlockHtlcMethod {
            method_name: UNLOCK_HTLC_METHOD_NAME,
        };
        let params = ProtocolParams::alphanet();
        let id = Hash::new(b"dp-preimage-len");

        let ok_blk = AccountBlock {
            amount: WireInt::ZERO,
            data: UnlockHtlcParam {
                id,
                preimage: vec![0xAA; HTLC_PREIMAGE_MAX_LENGTH],
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        assert_eq!(
            unlock.validate_send_block(&ok_blk, &params).unwrap(),
            CalldataCheck::Canonical
        );
        assert!(unlock
            .validate_send_block_dynamic_plasma(&ok_blk, &params)
            .is_ok());

        let long_blk = AccountBlock {
            amount: WireInt::ZERO,
            data: UnlockHtlcParam {
                id,
                preimage: vec![0xAA; HTLC_PREIMAGE_MAX_LENGTH + 1],
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        // Pre-DP ValidateSendBlock allows long preimages; DP rule rejects them.
        assert_eq!(
            unlock.validate_send_block(&long_blk, &params).unwrap(),
            CalldataCheck::Canonical
        );
        assert!(unlock
            .validate_send_block_dynamic_plasma(&long_blk, &params)
            .unwrap_err()
            .is_vm_error(VmError::InvalidPreimage));
    }

    #[test]
    fn htlc_sha3_sha256_proxy_unlock_and_reclaim_lifecycle() {
        let create = CreateHtlcMethod {
            method_name: CREATE_HTLC_METHOD_NAME,
        };
        let unlock = UnlockHtlcMethod {
            method_name: UNLOCK_HTLC_METHOD_NAME,
        };
        let reclaim = ReclaimHtlcMethod {
            method_name: RECLAIM_HTLC_METHOD_NAME,
        };
        let deny = DenyHtlcProxyUnlockMethod {
            method_name: DENY_HTLC_PROXY_UNLOCK_METHOD_NAME,
        };
        let allow = AllowHtlcProxyUnlockMethod {
            method_name: ALLOW_HTLC_PROXY_UNLOCK_METHOD_NAME,
        };
        assert_eq!(
            create.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_simple
        );
        assert_eq!(
            unlock.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_w_withdraw
        );
        assert_eq!(
            reclaim.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_w_withdraw
        );

        let maker = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let receiver = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let proxy = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();

        let mut h = GroupBTestHarness::new(
            HTLC_CONTRACT,
            100,
            10,
            SporkFlags(SporkFlags::HTLC | SporkFlags::DYNAMIC_PLASMA),
        );

        // SHA-256 HTLC + DenyProxyUnlock / AllowProxyUnlock.
        let secret = b"top-secret-preimage".to_vec();
        let sha256_id = Hash::new(b"htlc-sha256");
        let create_blk = AccountBlock {
            address: maker,
            hash: sha256_id,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from_u64(500),
            data: CreateHtlcParam {
                hash_locked: receiver,
                expiration_time: 200,
                hash_type: HASH_TYPE_SHA256,
                key_max_size: 32,
                hash_lock: hash_sha256_bytes(&secret).to_vec(),
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        create.receive_block(&mut h.ctx, &create_blk).unwrap();

        // Deny proxy unlock for receiver.
        let deny_blk = AccountBlock {
            address: receiver,
            amount: WireInt::ZERO,
            data: ABI_HTLC.pack_method_panic(DENY_HTLC_PROXY_UNLOCK_METHOD_NAME, &[]),
            ..Default::default()
        };
        deny.receive_block(&mut h.ctx, &deny_blk).unwrap();
        assert!(!get_htlc_proxy_unlock_status(&h.ctx, receiver).unwrap());

        let proxy_unlock_blk = AccountBlock {
            address: proxy,
            amount: WireInt::ZERO,
            data: UnlockHtlcParam {
                id: sha256_id,
                preimage: secret.clone(),
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        assert!(unlock
            .receive_block(&mut h.ctx, &proxy_unlock_blk)
            .unwrap_err()
            .is_vm_error(VmError::PermissionDenied));

        // Re-allow proxy unlock and unlock via proxy -> pays receiver.
        let allow_blk = AccountBlock {
            address: receiver,
            amount: WireInt::ZERO,
            data: ABI_HTLC.pack_method_panic(ALLOW_HTLC_PROXY_UNLOCK_METHOD_NAME, &[]),
            ..Default::default()
        };
        allow.receive_block(&mut h.ctx, &allow_blk).unwrap();
        assert!(get_htlc_proxy_unlock_status(&h.ctx, receiver).unwrap());

        let payouts = unlock.receive_block(&mut h.ctx, &proxy_unlock_blk).unwrap();
        assert_eq!(payouts.len(), 1);
        assert_eq!(payouts[0].to_address, receiver);
        assert_eq!(payouts[0].amount, WireInt::from_u64(500));

        // SHA3 HTLC reclaimed at expiration.
        let sha3_id = Hash::new(b"htlc-sha3");
        let create_sha3 = AccountBlock {
            address: maker,
            hash: sha3_id,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from_u64(777),
            data: CreateHtlcParam {
                hash_locked: receiver,
                expiration_time: 200,
                hash_type: HASH_TYPE_SHA3,
                key_max_size: 32,
                hash_lock: hash_bytes(&secret).to_vec(),
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        create.receive_block(&mut h.ctx, &create_sha3).unwrap();

        let reclaim_blk = AccountBlock {
            address: maker,
            amount: WireInt::ZERO,
            data: ABI_HTLC.pack_method_panic(RECLAIM_HTLC_METHOD_NAME, &[sha3_id.into()]),
            ..Default::default()
        };
        h.set_time(199);
        assert!(reclaim
            .receive_block(&mut h.ctx, &reclaim_blk)
            .unwrap_err()
            .is_vm_error(VmError::ReclaimNotDue));

        h.set_time(200);
        // Unlock at expiry fails with Expired.
        let expired_unlock = AccountBlock {
            address: receiver,
            amount: WireInt::ZERO,
            data: UnlockHtlcParam {
                id: sha3_id,
                preimage: secret,
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        assert!(unlock
            .receive_block(&mut h.ctx, &expired_unlock)
            .unwrap_err()
            .is_vm_error(VmError::Expired));

        // Non-maker reclaim fails with PermissionDenied.
        let other_reclaim = AccountBlock {
            address: receiver,
            amount: WireInt::ZERO,
            data: ABI_HTLC.pack_method_panic(RECLAIM_HTLC_METHOD_NAME, &[sha3_id.into()]),
            ..Default::default()
        };
        assert!(reclaim
            .receive_block(&mut h.ctx, &other_reclaim)
            .unwrap_err()
            .is_vm_error(VmError::PermissionDenied));

        // Maker reclaim succeeds and deletes entry.
        let refunds = reclaim.receive_block(&mut h.ctx, &reclaim_blk).unwrap();
        assert_eq!(refunds.len(), 1);
        assert_eq!(refunds[0].to_address, maker);
        assert_eq!(refunds[0].amount, WireInt::from_u64(777));
        assert!(matches!(
            definition::get_htlc_info(&h.ctx.storage(), sha3_id),
            Err(DefinitionError::Vm(VmError::DataNonExistent))
        ));
    }
}
