//! HTLC embedded-contract implementation (`Create`, `Reclaim`, `Unlock`, `DenyProxyUnlock`,
//! `AllowProxyUnlock`).
//!
//! 1:1 port of Go `vm/embedded/implementation/htlc.go` and `htlc_test.go`, including:
//! - `UnlockHtlcMethod::validate_send_block_dynamic_plasma` (`CheckUnlockPreimageLength`)
//! - All 4 Bend fault-injection hooks (`htlc-unlock-keeps-entry`, `htlc-expired-unlock-succeeds`,
//!   `htlc-reclaim-before-expiry`, `htlc-reclaim-by-anyone`) strictly gated behind
//!   `#[cfg(feature = "bend-faults")]`.

use num_bigint::Sign;
use zenon_abi::constants::{PlasmaTable, VmError, HTLC_PREIMAGE_MAX_LENGTH};
use zenon_abi::definition::{
    self, CreateHtlcParam, DefinitionError, HtlcInfo, HtlcProxyUnlockInfo, UnlockHtlcParam,
    ABI_HTLC, HASH_TYPE_SHA256, HASH_TYPE_SHA3,
};
use zenon_common::crypto::{hash_bytes, hash_sha256_bytes};
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{Address, Hash, HTLC_CONTRACT};
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::bend_faults;
use crate::embedded::EmbeddedMethod;
use crate::error::{VmExecError, VmResult};
use crate::vm_context::AccountVmContext;

/// Reports whether `address` accepts proxy unlocks (`implementation.GetHtlcProxyUnlockStatus`):
/// its stored `HtlcProxyUnlockInfo` if present, or `true` by default.
pub fn get_htlc_proxy_unlock_status(
    context: &dyn AccountVmContext,
    address: Address,
) -> VmResult<bool> {
    match definition::get_htlc_proxy_unlock_info(&*context.storage(), address) {
        Ok(info) => Ok(info.allowed),
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(true),
        Err(err) => Err(err.into()),
    }
}

pub(crate) fn check_htlc(param: &CreateHtlcParam) -> VmResult<()> {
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
pub fn check_unlock_preimage_length(param: &UnlockHtlcParam) -> VmResult<()> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = CreateHtlcParam::unpack(&block.data).map_err(|_| VmError::UnpackError)?;
        check_htlc(&param)?;

        if block.amount.sign() != Sign::Plus {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "htlc",
                address = %block.address,
                "invalid create - cannot create zero amount"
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
                contract = "htlc",
                address = %send_block.address,
                reason = %err,
                "invalid create - syntactic validation failed"
            );
            return Err(err);
        }

        let param = deal_with_err(CreateHtlcParam::unpack(&send_block.data));
        let momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let now = system_time_to_unix_secs(momentum.timestamp_time());

        if now >= param.expiration_time {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "htlc",
                address = %send_block.address,
                time = now,
                expiration_time = param.expiration_time,
                "invalid create - cannot create already expired"
            );
            return Err(VmError::InvalidExpirationTime.into());
        }

        let htlc_info = HtlcInfo {
            id: send_block.hash,
            time_locked: send_block.address,
            hash_locked: param.hash_locked,
            token_standard: send_block.token_standard,
            amount: send_block.amount.clone(),
            expiration_time: param.expiration_time,
            hash_type: param.hash_type,
            key_max_size: param.key_max_size,
            hash_lock: param.hash_lock,
        };

        deal_with_err(htlc_info.save(&*context.storage()));
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "htlc",
            htlc_info = %htlc_info,
            "created"
        );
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
    fn unpack(&self, data: &[u8]) -> VmResult<Hash> {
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

        block.data = ABI_HTLC.pack_method(self.method_name, &[id.into()])?;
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
                contract = "htlc",
                address = %send_block.address,
                reason = %err,
                "invalid reclaim - syntactic validation failed"
            );
            return Err(err);
        }

        let id = deal_with_err(self.unpack(&send_block.data));
        let storage = context.storage();
        let htlc_info = match definition::get_htlc_info(&*storage, id) {
            Ok(info) => info,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                tracing::debug!(
                    target: targets::EMBEDDED,
                    contract = "htlc",
                    id = %id,
                    address = %send_block.address,
                    "invalid reclaim - entry does not exist"
                );
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err(err)),
        };

        // Only timeLocked can reclaim.
        if htlc_info.time_locked != send_block.address
            && !bend_faults::is_fault_armed(bend_faults::HTLC_RECLAIM_BY_ANYONE)
        {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "htlc",
                id = %htlc_info.id,
                address = %send_block.address,
                "invalid reclaim - permission denied"
            );
            return Err(VmError::PermissionDenied.into());
        }

        let momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let now = system_time_to_unix_secs(momentum.timestamp_time());

        // Can only reclaim at or after expiration.
        if now < htlc_info.expiration_time
            && !bend_faults::is_fault_armed(bend_faults::HTLC_RECLAIM_BEFORE_EXPIRY)
        {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "htlc",
                id = %htlc_info.id,
                address = %send_block.address,
                time = now,
                expiration_time = htlc_info.expiration_time,
                "invalid reclaim - entry not expired"
            );
            return Err(VmError::ReclaimNotDue.into());
        }

        deal_with_err(htlc_info.delete(&*storage));
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "htlc",
            htlc_info = %htlc_info,
            "reclaimed"
        );

        Ok(vec![AccountBlock {
            address: HTLC_CONTRACT,
            to_address: htlc_info.time_locked,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: htlc_info.amount,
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = UnlockHtlcParam::unpack(&block.data).map_err(|_| VmError::UnpackError)?;

        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = param.pack()?;
        Ok(())
    }

    fn validate_send_block_dynamic_plasma(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = UnlockHtlcParam::unpack(&block.data).map_err(|_| VmError::UnpackError)?;
        check_unlock_preimage_length(&param)
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        if let Err(err) = self.validate_send_block(send_block, context.params()) {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "htlc",
                address = %send_block.address,
                reason = %err,
                "invalid unlock - syntactic validation failed"
            );
            return Err(err);
        }

        let param = deal_with_err(UnlockHtlcParam::unpack(&send_block.data));
        let storage = context.storage();
        let htlc_info = match definition::get_htlc_info(&*storage, param.id) {
            Ok(info) => info,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                tracing::debug!(
                    target: targets::EMBEDDED,
                    contract = "htlc",
                    id = %param.id,
                    address = %send_block.address,
                    "invalid unlock - entry does not exist"
                );
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err(err)),
        };

        let allow_proxy_unlock =
            deal_with_err(get_htlc_proxy_unlock_status(context, htlc_info.hash_locked));
        if !allow_proxy_unlock && send_block.address != htlc_info.hash_locked {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "htlc",
                id = %htlc_info.id,
                address = %send_block.address,
                "invalid unlock - permission denied"
            );
            return Err(VmError::PermissionDenied.into());
        }

        let momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let now = system_time_to_unix_secs(momentum.timestamp_time());

        // Can only unlock strictly before expiration time.
        if now >= htlc_info.expiration_time {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "htlc",
                id = %htlc_info.id,
                address = %send_block.address,
                time = now,
                expiration_time = htlc_info.expiration_time,
                "invalid unlock - entry is expired"
            );
            if bend_faults::is_fault_armed(bend_faults::HTLC_EXPIRED_UNLOCK_SUCCEEDS) {
                return Ok(Vec::new());
            }
            return Err(VmError::Expired.into());
        }

        if param.preimage.len() > htlc_info.key_max_size as usize {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "htlc",
                id = %htlc_info.id,
                address = %send_block.address,
                preimage_size = param.preimage.len(),
                max_size = htlc_info.key_max_size,
                "invalid unlock - preimage size greater than entry KeyMaxSize"
            );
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
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "htlc",
                id = %htlc_info.id,
                address = %send_block.address,
                preimage = %hex::encode(&param.preimage),
                "invalid unlock - wrong preimage"
            );
            return Err(VmError::InvalidPreimage.into());
        }

        if !bend_faults::is_fault_armed(bend_faults::HTLC_UNLOCK_KEEPS_ENTRY) {
            deal_with_err(htlc_info.delete(&*storage));
        }
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "htlc",
            htlc_info = %htlc_info,
            preimage = %hex::encode(&param.preimage),
            "unlocked"
        );

        Ok(vec![AccountBlock {
            address: HTLC_CONTRACT,
            to_address: htlc_info.hash_locked,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: htlc_info.amount,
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_HTLC
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_HTLC.pack_method(self.method_name, &[])?;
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
                contract = "htlc",
                address = %send_block.address,
                reason = %err,
                "invalid deny proxy unlock - syntactic validation failed"
            );
            return Err(err);
        }

        let info = HtlcProxyUnlockInfo {
            address: send_block.address,
            allowed: false,
        };
        info.save(&*context.storage())?;
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "htlc",
            address = %send_block.address,
            "deny proxy unlock"
        );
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_HTLC
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_HTLC.pack_method(self.method_name, &[])?;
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
                contract = "htlc",
                address = %send_block.address,
                reason = %err,
                "invalid allow proxy unlock - syntactic validation failed"
            );
            return Err(err);
        }

        let info = HtlcProxyUnlockInfo {
            address: send_block.address,
            allowed: true,
        };
        info.save(&*context.storage())?;
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "htlc",
            address = %send_block.address,
            "allow proxy unlock"
        );
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;

    use num_bigint::BigInt;
    use zenon_abi::constants::ALPHANET_PLASMA_TABLE;
    use zenon_abi::definition::{
        ALLOW_HTLC_PROXY_UNLOCK_METHOD_NAME, CREATE_HTLC_METHOD_NAME,
        DENY_HTLC_PROXY_UNLOCK_METHOD_NAME, RECLAIM_HTLC_METHOD_NAME, UNLOCK_HTLC_METHOD_NAME,
    };
    use zenon_chain::account::new_account_store;
    use zenon_chain::store::{Account, AccountMailbox, Cache, Momentum};
    use zenon_chain::ChainError;
    use zenon_common::db::{new_mem_db, Db, Patch};
    use zenon_common::ticker::{new_ticker, Ticker};
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{
        AccountHeader, HashHeight, PillarDelegationDetail, ZenonTokenStandard, ZNN_TOKEN_STANDARD,
    };
    use zenon_consensus::{ConsensusError, EpochStats, PillarReader};
    use zenon_nom::Momentum as NomMomentum;

    use super::*;

    fn default_htlc_param() -> CreateHtlcParam {
        CreateHtlcParam {
            hash_locked: HTLC_CONTRACT,
            expiration_time: 1_000_000_000,
            hash_type: HASH_TYPE_SHA3,
            key_max_size: 32,
            hash_lock: hex::decode(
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

    struct HtlcTestContext {
        account: Arc<dyn Account>,
        momentum: NomMomentum,
        params: Arc<ProtocolParams>,
    }

    impl HtlcTestContext {
        fn new(timestamp_unix: i64) -> Self {
            let m = NomMomentum {
                chain_identifier: 100,
                height: 10,
                timestamp_unix: timestamp_unix as u64,
                timestamp: Some(unix_secs_to_system_time(timestamp_unix)),
                ..Default::default()
            };
            Self {
                account: new_account_store(HTLC_CONTRACT, new_mem_db()),
                momentum: m,
                params: Arc::new(ProtocolParams::alphanet()),
            }
        }

        fn set_time(&mut self, timestamp_unix: i64) {
            self.momentum.timestamp_unix = timestamp_unix as u64;
            self.momentum.timestamp = Some(unix_secs_to_system_time(timestamp_unix));
        }
    }

    impl Account for HtlcTestContext {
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

    impl PillarReader for HtlcTestContext {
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

    impl AccountVmContext for HtlcTestContext {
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
            true
        }
        fn is_ptlc_spork_enforced(&self) -> bool {
            false
        }
    }

    #[test]
    fn htlc_unlock_dynamic_plasma_preimage_length_check() {
        let unlock = UnlockHtlcMethod {
            method_name: UNLOCK_HTLC_METHOD_NAME,
        };
        let params = ProtocolParams::alphanet();
        let id = Hash::new(b"dp-preimage-len");

        let mut ok_blk = AccountBlock {
            amount: BigInt::ZERO,
            data: UnlockHtlcParam {
                id,
                preimage: vec![0xAA; HTLC_PREIMAGE_MAX_LENGTH],
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        assert!(unlock.validate_send_block(&mut ok_blk, &params).is_ok());
        assert!(unlock
            .validate_send_block_dynamic_plasma(&ok_blk, &params)
            .is_ok());

        let mut long_blk = AccountBlock {
            amount: BigInt::ZERO,
            data: UnlockHtlcParam {
                id,
                preimage: vec![0xAA; HTLC_PREIMAGE_MAX_LENGTH + 1],
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        // Pre-DP ValidateSendBlock allows long preimages; DP rule rejects them.
        assert!(unlock.validate_send_block(&mut long_blk, &params).is_ok());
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

        let mut ctx = HtlcTestContext::new(100);

        // SHA-256 HTLC + DenyProxyUnlock / AllowProxyUnlock.
        let secret = b"top-secret-preimage".to_vec();
        let sha256_id = Hash::new(b"htlc-sha256");
        let mut create_blk = AccountBlock {
            address: maker,
            hash: sha256_id,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: BigInt::from(500),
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
        create.receive_block(&mut ctx, &mut create_blk).unwrap();

        // Deny proxy unlock for receiver.
        let mut deny_blk = AccountBlock {
            address: receiver,
            amount: BigInt::ZERO,
            data: ABI_HTLC.pack_method_panic(DENY_HTLC_PROXY_UNLOCK_METHOD_NAME, &[]),
            ..Default::default()
        };
        deny.receive_block(&mut ctx, &mut deny_blk).unwrap();
        assert!(!get_htlc_proxy_unlock_status(&ctx, receiver).unwrap());

        let mut proxy_unlock_blk = AccountBlock {
            address: proxy,
            amount: BigInt::ZERO,
            data: UnlockHtlcParam {
                id: sha256_id,
                preimage: secret.clone(),
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        assert!(unlock
            .receive_block(&mut ctx, &mut proxy_unlock_blk)
            .unwrap_err()
            .is_vm_error(VmError::PermissionDenied));

        // Re-allow proxy unlock and unlock via proxy -> pays receiver.
        let mut allow_blk = AccountBlock {
            address: receiver,
            amount: BigInt::ZERO,
            data: ABI_HTLC.pack_method_panic(ALLOW_HTLC_PROXY_UNLOCK_METHOD_NAME, &[]),
            ..Default::default()
        };
        allow.receive_block(&mut ctx, &mut allow_blk).unwrap();
        assert!(get_htlc_proxy_unlock_status(&ctx, receiver).unwrap());

        let payouts = unlock
            .receive_block(&mut ctx, &mut proxy_unlock_blk)
            .unwrap();
        assert_eq!(payouts.len(), 1);
        assert_eq!(payouts[0].to_address, receiver);
        assert_eq!(payouts[0].amount, BigInt::from(500));

        // SHA3 HTLC reclaimed at expiration.
        let sha3_id = Hash::new(b"htlc-sha3");
        let mut create_sha3 = AccountBlock {
            address: maker,
            hash: sha3_id,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: BigInt::from(777),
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
        create.receive_block(&mut ctx, &mut create_sha3).unwrap();

        let mut reclaim_blk = AccountBlock {
            address: maker,
            amount: BigInt::ZERO,
            data: ABI_HTLC.pack_method_panic(RECLAIM_HTLC_METHOD_NAME, &[sha3_id.into()]),
            ..Default::default()
        };
        ctx.set_time(199);
        assert!(reclaim
            .receive_block(&mut ctx, &mut reclaim_blk)
            .unwrap_err()
            .is_vm_error(VmError::ReclaimNotDue));

        ctx.set_time(200);
        // Unlock at expiry fails with Expired.
        let mut expired_unlock = AccountBlock {
            address: receiver,
            amount: BigInt::ZERO,
            data: UnlockHtlcParam {
                id: sha3_id,
                preimage: secret,
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        assert!(unlock
            .receive_block(&mut ctx, &mut expired_unlock)
            .unwrap_err()
            .is_vm_error(VmError::Expired));

        // Non-maker reclaim fails with PermissionDenied.
        let mut other_reclaim = AccountBlock {
            address: receiver,
            amount: BigInt::ZERO,
            data: ABI_HTLC.pack_method_panic(RECLAIM_HTLC_METHOD_NAME, &[sha3_id.into()]),
            ..Default::default()
        };
        assert!(reclaim
            .receive_block(&mut ctx, &mut other_reclaim)
            .unwrap_err()
            .is_vm_error(VmError::PermissionDenied));

        // Maker reclaim succeeds and deletes entry.
        let refunds = reclaim.receive_block(&mut ctx, &mut reclaim_blk).unwrap();
        assert_eq!(refunds.len(), 1);
        assert_eq!(refunds[0].to_address, maker);
        assert_eq!(refunds[0].amount, BigInt::from(777));
        assert!(matches!(
            definition::get_htlc_info(&*ctx.storage(), sha3_id),
            Err(DefinitionError::Vm(VmError::DataNonExistent))
        ));
    }
}
