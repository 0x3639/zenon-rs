//! Embedded contract dispatch, spork-variant registry, immutable-block [`CalldataCheck`],
//! and PL-8 trailing-bytes check.
//!
//! 1:1 port of Go `vm/embedded/embedded.go`.

pub mod implementation;

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use zenon_abi::abi::AbiContract;
use zenon_abi::constants::{PlasmaTable, VmError};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{is_embedded_address, Address};
use zenon_nom::AccountBlock;

use crate::error::{ExecError, ExecResult};
use crate::vm_context::{EmbeddedVmCtx, SporkQuery};

/// Result of canonical ABI calldata validation on an immutable [`AccountBlock`]
/// (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §5.3, PR #339 without `&mut` mutation or clones).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalldataCheck {
    /// `block.data` already matches canonical `ABI.pack_method(...)` output byte-for-byte.
    Canonical,
    /// `block.data` unpacked cleanly, but its canonical re-encoding differs from `block.data`.
    ///
    /// - External block verification deterministically rejects with `VerifierError::AbHashInvalid`.
    /// - Local unsigned template generation substitutes these canonical bytes before hashing/signing.
    Normalized(Vec<u8>),
}

impl CalldataCheck {
    /// Compares `original` (`block.data`) against `repacked` canonical ABI bytes.
    #[inline]
    #[must_use]
    pub fn compare(original: &[u8], repacked: Vec<u8>) -> Self {
        if original == repacked.as_slice() {
            Self::Canonical
        } else {
            Self::Normalized(repacked)
        }
    }

    /// Returns `true` if the block's calldata was already canonical.
    #[inline]
    #[must_use]
    pub const fn is_canonical(&self) -> bool {
        matches!(self, Self::Canonical)
    }

    /// Consumes `self`, returning `Some(canonical_bytes)` if normalization changed the bytes.
    #[inline]
    #[must_use]
    pub fn into_normalized(self) -> Option<Vec<u8>> {
        match self {
            Self::Canonical => None,
            Self::Normalized(bytes) => Some(bytes),
        }
    }
}

/// Executable method of an embedded system contract (`embedded.Method`).
pub trait EmbeddedMethod: Send + Sync {
    /// Returns the plasma tier required to call this method (`Method.GetPlasma`).
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64>;

    /// Statically checks an immutable send `block` and reports whether `block.data` already
    /// matches canonical ABI encoding or requires normalization (`Method.ValidateSendBlock`).
    ///
    /// Receives per-instance [`ProtocolParams`] so spork addresses, staking durations, guardian
    /// bounds, etc. never touch mutable global statics.
    fn validate_send_block(
        &self,
        block: &AccountBlock,
        params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck>;

    /// Per-method send rules enforced ONLY once `DynamicPlasmaSpork` is active
    /// (`vm.checkSporkGatedSendRules`).
    ///
    /// Invoked by `Vm::apply_send` immediately after [`Self::validate_send_block`] when
    /// `context.is_dynamic_plasma_spork_enforced()` is `true`. Defaults to `Ok(())`.
    ///
    /// Overridden by the 8 spork-gated methods:
    /// - Liquidity `SetTokenTuple` (issue #198)
    /// - HTLC `Unlock` (`CheckUnlockPreimageLength`)
    /// - Bridge `UpdateWrapRequest` & `UnwrapToken` (`CheckSignatureStringLength`)
    /// - Bridge & Liquidity `NominateGuardians` (`check_nominated_guardians`, issue #229)
    /// - Bridge `ChangeTssECDSAPubKey` (`CheckCompressedECDSAPubKey`, PR #347)
    /// - Bridge `RemoveTokenPair` (zero token standard, go-zenon-v1 #151)
    fn validate_send_block_dynamic_plasma(
        &self,
        _block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<()> {
        Ok(())
    }

    /// Executes the contract method against `ctx` when the VM auto-generates a
    /// `ContractReceive` block (`Method.ReceiveBlock`).
    ///
    /// Returns descendant `BlockTypeContractSend` blocks to emit; returning
    /// `Err(ExecError::Revert(_) | ExecError::RevertMsg(_))` rolls back `ctx` to `saved_cp` and
    /// refunds any sent tokens, whereas `Err(ExecError::VmRunPanic(_))` /
    /// `Err(ExecError::FatalStore(_))` / `Err(ExecError::Internal(_))` aborts without producing a
    /// status-2 block.
    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>>;
}

/// Dispatch table for one embedded contract: ABI definition plus method-name map
/// (`embedded.embeddedImplementation`).
pub struct SimpleContract {
    pub methods: HashMap<String, Arc<dyn EmbeddedMethod>>,
    pub abi: &'static AbiContract,
}

impl SimpleContract {
    /// Creates a [`SimpleContract`] from an ABI and method map.
    pub fn new(
        abi: &'static AbiContract,
        methods: HashMap<String, Arc<dyn EmbeddedMethod>>,
    ) -> Self {
        Self { methods, abi }
    }

    /// Creates a [`SimpleContract`] from an ABI and an iterator of `(method_name, method)` pairs.
    pub fn from_entries<I>(abi: &'static AbiContract, entries: I) -> Self
    where
        I: IntoIterator<Item = (&'static str, Arc<dyn EmbeddedMethod>)>,
    {
        let methods = entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect();
        Self { methods, abi }
    }

    /// Inserts or replaces a method by ABI name.
    pub fn insert(&mut self, name: impl Into<String>, method: Arc<dyn EmbeddedMethod>) {
        self.methods.insert(name.into(), method);
    }
}

/// Bitmask of the 5 sporks consulted by [`get_embedded_method`] and [`check_no_trailing_bytes`],
/// implementing the legacy spork implication ladder (`Htlc -> BridgeAndLiquidity -> Accelerator`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SporkFlags(pub u8);

impl SporkFlags {
    pub const ACCELERATOR: u8 = 1 << 0;
    pub const BRIDGE_AND_LIQUIDITY: u8 = 1 << 1;
    pub const HTLC: u8 = 1 << 2;
    pub const DYNAMIC_PLASMA: u8 = 1 << 3;
    pub const PTLC: u8 = 1 << 4;

    /// Total number of precomputed variant table entries (`1 << 5 = 32`).
    pub const COMBINATIONS: usize = 1 << 5;

    /// Closes the legacy spork implication ladder downwards:
    /// - `Htlc` implies `BridgeAndLiquidity`
    /// - `BridgeAndLiquidity` implies `Accelerator`
    ///
    /// `DynamicPlasma` and `Ptlc` are independent bits.
    #[inline]
    pub const fn normalize(mut self) -> Self {
        if self.0 & Self::HTLC != 0 {
            self.0 |= Self::BRIDGE_AND_LIQUIDITY;
        }
        if self.0 & Self::BRIDGE_AND_LIQUIDITY != 0 {
            self.0 |= Self::ACCELERATOR;
        }
        self
    }

    /// Computes the normalized [`SporkFlags`] active at `context`'s acknowledged momentum.
    pub fn from_context(context: &(impl SporkQuery + ?Sized)) -> ExecResult<Self> {
        let mut bits = 0u8;
        if context.is_accelerator_spork_enforced()? {
            bits |= Self::ACCELERATOR;
        }
        if context.is_bridge_and_liquidity_spork_enforced()? {
            bits |= Self::BRIDGE_AND_LIQUIDITY;
        }
        if context.is_htlc_spork_enforced()? {
            bits |= Self::HTLC;
        }
        if context.is_dynamic_plasma_spork_enforced()? {
            bits |= Self::DYNAMIC_PLASMA;
        }
        if context.is_ptlc_spork_enforced()? {
            bits |= Self::PTLC;
        }
        Ok(Self(bits).normalize())
    }

    #[inline]
    pub const fn has_accelerator(self) -> bool {
        self.0 & Self::ACCELERATOR != 0
    }

    #[inline]
    pub const fn has_bridge_and_liquidity(self) -> bool {
        self.0 & Self::BRIDGE_AND_LIQUIDITY != 0
    }

    #[inline]
    pub const fn has_htlc(self) -> bool {
        self.0 & Self::HTLC != 0
    }

    #[inline]
    pub const fn has_dynamic_plasma(self) -> bool {
        self.0 & Self::DYNAMIC_PLASMA != 0
    }

    #[inline]
    pub const fn has_ptlc(self) -> bool {
        self.0 & Self::PTLC != 0
    }

    #[inline]
    pub const fn index(self) -> usize {
        (self.0 as usize) & (Self::COMBINATIONS - 1)
    }
}

/// Computes the variant-table index (`0..32`) for `context` (`embedded.sporkVariantKey`).
#[inline]
pub fn spork_variant_key(context: &(impl SporkQuery + ?Sized)) -> ExecResult<usize> {
    Ok(SporkFlags::from_context(context)?.index())
}

type VariantTable = [HashMap<Address, SimpleContract>; SporkFlags::COMBINATIONS];

static EMBEDDED_VARIANTS: OnceLock<VariantTable> = OnceLock::new();

fn build_embedded_variants() -> VariantTable {
    std::array::from_fn(|key| {
        let sporks = SporkFlags(key as u8).normalize();
        let mut map = HashMap::new();
        for (addr, contract) in implementation::group_a::contracts_for_sporks(sporks)
            .into_iter()
            .chain(implementation::group_b::contracts_for_sporks(sporks))
        {
            map.insert(addr, contract);
        }
        map
    })
}

fn variants() -> &'static VariantTable {
    EMBEDDED_VARIANTS.get_or_init(build_embedded_variants)
}

/// Pure spork-flag lookup resolving an embedded contract method by `sporks`, `address`, and
/// `abi_selector`.
pub fn get_embedded_method_for_flags(
    sporks: SporkFlags,
    address: Address,
    abi_selector: &[u8],
) -> Result<Arc<dyn EmbeddedMethod>, VmError> {
    if !is_embedded_address(address) {
        return Err(VmError::NotContractAddress);
    }

    let contracts_map = &variants()[sporks.normalize().index()];
    let Some(contract) = contracts_map.get(&address) else {
        return Err(VmError::ContractDoesntExist);
    };

    if let Ok(method) = contract.abi.method_by_id(abi_selector) {
        if let Some(impl_method) = contract.methods.get(&method.name) {
            return Ok(Arc::clone(impl_method));
        }
    }
    Err(VmError::ContractMethodNotFound)
}

/// Resolves an embedded contract method by contract `address` and `abi_selector` bytes
/// (`embedded.GetEmbeddedMethod`).
///
/// - Returns `Err(ExecError::Revert(VmError::NotContractAddress))` if `address` is not an embedded
///   contract address.
/// - Returns `Err(ExecError::Revert(VmError::ContractDoesntExist))` if no contract is active at
///   `address` under the context's spork state.
/// - Returns `Err(ExecError::Revert(VmError::ContractMethodNotFound))` if the selector does not
///   resolve to an active method on that contract.
pub fn get_embedded_method(
    context: &(impl SporkQuery + ?Sized),
    address: Address,
    abi_selector: &[u8],
) -> ExecResult<Arc<dyn EmbeddedMethod>> {
    if !is_embedded_address(address) {
        return Err(ExecError::Revert(VmError::NotContractAddress));
    }
    let sporks = SporkFlags::from_context(context)?;
    get_embedded_method_for_flags(sporks, address, abi_selector).map_err(ExecError::Revert)
}

/// Pure spork-flag trailing-bytes check (`embedded.CheckNoTrailingBytes`, PR #339 / PL-8).
pub fn check_no_trailing_bytes_for_flags(
    sporks: SporkFlags,
    address: Address,
    data: &[u8],
) -> Result<(), VmError> {
    if !is_embedded_address(address) || data.len() <= 4 {
        return Ok(());
    }

    let contracts_map = &variants()[sporks.normalize().index()];
    let Some(contract) = contracts_map.get(&address) else {
        return Ok(());
    };

    contract.abi.check_no_trailing_bytes(data)
}

/// Verifies that `data` carries no trailing bytes past the canonical ABI-encoded arguments of the
/// selected embedded method (`embedded.CheckNoTrailingBytes`, PR #339 / PL-8).
///
/// Returns `Ok(())` when `address` is not an embedded contract, `data.len() <= 4`, the contract
/// or selector is unknown, or unpacking/packing fails (deferring those errors to
/// `ValidateSendBlock`). Returns `Err(ExecError::Revert(VmError::AbDataTrailingBytes))` when
/// `repacked.len() + 4 != data.len()`.
pub fn check_no_trailing_bytes(
    context: &(impl SporkQuery + ?Sized),
    address: Address,
    data: &[u8],
) -> ExecResult<()> {
    if !is_embedded_address(address) || data.len() <= 4 {
        return Ok(());
    }
    let sporks = SporkFlags::from_context(context)?;
    check_no_trailing_bytes_for_flags(sporks, address, data).map_err(ExecError::Revert)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zenon_abi::abi::AbiValue;
    use zenon_abi::constants::ALPHANET_PLASMA_TABLE;
    use zenon_abi::definition::{
        self, ABI_ACCELERATOR, ABI_BRIDGE, ABI_LIQUIDITY, ABI_PLASMA, ABI_PTLC,
        COLLECT_REWARD_METHOD_NAME, CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME,
        EMERGENCY_METHOD_NAME, FUSE_METHOD_NAME, POINT_TYPE_ED25519,
        RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME, SET_VARIABLES_METHOD_NAME, UPDATE_METHOD_NAME,
    };
    use zenon_common::encoding::hex::encode_hex;
    use zenon_common::params::ProtocolParams;
    use zenon_common::types::{
        Address, Hash, ACCELERATOR_CONTRACT, BRIDGE_CONTRACT, LIQUIDITY_CONTRACT, PLASMA_CONTRACT,
        PTLC_CONTRACT,
    };

    use super::*;

    /// Context stub answering only the five spork flags (matching Go `sporkLadderContext` and
    /// `testTrailingBytesContext`).
    struct SporkTestContext {
        params: Arc<ProtocolParams>,
        accelerator: bool,
        bridge_and_liquidity: bool,
        htlc: bool,
        dynamic_plasma: bool,
        ptlc: bool,
    }

    impl SporkTestContext {
        fn all_enforced(dp: bool) -> Self {
            Self {
                params: Arc::new(ProtocolParams::default()),
                accelerator: true,
                bridge_and_liquidity: true,
                htlc: true,
                dynamic_plasma: dp,
                ptlc: true,
            }
        }
    }

    impl SporkQuery for SporkTestContext {
        fn params(&self) -> &Arc<ProtocolParams> {
            &self.params
        }
        fn is_accelerator_spork_enforced(&self) -> ExecResult<bool> {
            Ok(self.accelerator)
        }
        fn is_htlc_spork_enforced(&self) -> ExecResult<bool> {
            Ok(self.htlc)
        }
        fn is_bridge_and_liquidity_spork_enforced(&self) -> ExecResult<bool> {
            Ok(self.bridge_and_liquidity)
        }
        fn is_dynamic_plasma_spork_enforced(&self) -> ExecResult<bool> {
            Ok(self.dynamic_plasma)
        }
        fn is_ptlc_spork_enforced(&self) -> ExecResult<bool> {
            Ok(self.ptlc)
        }
        fn is_embedded_refund_spork_enforced(&self) -> ExecResult<bool> {
            Ok(false)
        }
        fn is_epoch_reward_terms_spork_enforced(&self) -> ExecResult<bool> {
            Ok(false)
        }
    }

    #[test]
    fn spork_ladder_closes_downwards() {
        // HTLC alone implies BridgeAndLiquidity AND Accelerator
        let htlc = SporkFlags(SporkFlags::HTLC).normalize();
        assert!(htlc.has_htlc());
        assert!(htlc.has_bridge_and_liquidity());
        assert!(htlc.has_accelerator());
        assert!(!htlc.has_dynamic_plasma());
        assert!(!htlc.has_ptlc());

        // BridgeAndLiquidity alone implies Accelerator, NOT HTLC
        let bridge = SporkFlags(SporkFlags::BRIDGE_AND_LIQUIDITY).normalize();
        assert!(!bridge.has_htlc());
        assert!(bridge.has_bridge_and_liquidity());
        assert!(bridge.has_accelerator());

        // Accelerator alone implies nothing higher
        let accel = SporkFlags(SporkFlags::ACCELERATOR).normalize();
        assert!(!accel.has_htlc());
        assert!(!accel.has_bridge_and_liquidity());
        assert!(accel.has_accelerator());

        // DynamicPlasma and PTLC are independent of the legacy ladder
        let dp_ptlc = SporkFlags(SporkFlags::DYNAMIC_PLASMA | SporkFlags::PTLC).normalize();
        assert!(!dp_ptlc.has_accelerator());
        assert!(!dp_ptlc.has_bridge_and_liquidity());
        assert!(!dp_ptlc.has_htlc());
        assert!(dp_ptlc.has_dynamic_plasma());
        assert!(dp_ptlc.has_ptlc());

        // Every normalized key is idempotent and in 0..32
        for raw in 0u8..32 {
            let norm = SporkFlags(raw).normalize();
            assert_eq!(norm.normalize(), norm);
            assert!(norm.index() < SporkFlags::COMBINATIONS);
            if norm.has_htlc() {
                assert!(norm.has_bridge_and_liquidity());
                assert!(norm.has_accelerator());
            }
            if norm.has_bridge_and_liquidity() {
                assert!(norm.has_accelerator());
            }
        }
    }

    /// 1:1 port of Go `vm/embedded/embedded_test.go::TestDumpContractsABIMethods`.
    #[test]
    fn dump_contracts_abi_methods_matches_go() {
        let all = &variants()[SporkFlags(0x1f).normalize().index()];
        assert_eq!(all.len(), 12);

        let mut dumps: Vec<String> = Vec::new();
        for (addr, contract) in all {
            for method in contract.abi.methods.values() {
                dumps.push(format!(
                    r#"{{"address":"{}", "name":"{}", "id":"{}", "signature":"{}"}}"#,
                    addr,
                    method.name,
                    encode_hex(method.id().as_slice()),
                    method.sig()
                ));
            }
        }
        dumps.sort();
        let got = format!("[\n{}\n]", dumps.join("\n"));

        const EXPECTED: &str = r#"[
{"address":"z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22", "name":"AddPhase", "id":"c7e13ddc", "signature":"AddPhase(hash,string,string,string,uint256,uint256)"}
{"address":"z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22", "name":"CreateProject", "id":"77c044b6", "signature":"CreateProject(string,string,string,uint256,uint256)"}
{"address":"z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22", "name":"Donate", "id":"cb7f8b2a", "signature":"Donate()"}
{"address":"z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22", "name":"Update", "id":"20093ea6", "signature":"Update()"}
{"address":"z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22", "name":"UpdatePhase", "id":"c1d7d323", "signature":"UpdatePhase(hash,string,string,string,uint256,uint256)"}
{"address":"z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22", "name":"VoteByName", "id":"5c6c1064", "signature":"VoteByName(hash,string,uint8)"}
{"address":"z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22", "name":"VoteByProdAddress", "id":"90ed001c", "signature":"VoteByProdAddress(hash,uint8)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"ChangeAdministrator", "id":"4f6bef7c", "signature":"ChangeAdministrator(address)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"ChangeTssECDSAPubKey", "id":"15a0c641", "signature":"ChangeTssECDSAPubKey(string,string,string)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"Emergency", "id":"fa4ba15f", "signature":"Emergency()"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"Halt", "id":"72334d21", "signature":"Halt(string)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"NominateGuardians", "id":"688ac608", "signature":"NominateGuardians(address[])"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"ProposeAdministrator", "id":"1ca313bd", "signature":"ProposeAdministrator(address)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"Redeem", "id":"d4e06c79", "signature":"Redeem(hash,uint32)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"RemoveNetwork", "id":"3d36aac1", "signature":"RemoveNetwork(uint32,uint32)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"RemoveTokenPair", "id":"b497bf39", "signature":"RemoveTokenPair(uint32,uint32,tokenStandard,string)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"RevokeUnwrapRequest", "id":"fa7c7f3d", "signature":"RevokeUnwrapRequest(hash,uint32)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"SetAllowKeyGen", "id":"4b9b3ecb", "signature":"SetAllowKeyGen(bool)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"SetBridgeMetadata", "id":"96be29e3", "signature":"SetBridgeMetadata(string)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"SetNetwork", "id":"e4f0c639", "signature":"SetNetwork(uint32,uint32,string,string,string)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"SetNetworkMetadata", "id":"ebea4402", "signature":"SetNetworkMetadata(uint32,uint32,string)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"SetOrchestratorInfo", "id":"eed69856", "signature":"SetOrchestratorInfo(uint64,uint32,uint32,uint32)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"SetRedeemDelay", "id":"fd2411ec", "signature":"SetRedeemDelay(uint64)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"SetTokenPair", "id":"d5292476", "signature":"SetTokenPair(uint32,uint32,tokenStandard,string,bool,bool,bool,uint256,uint32,uint32,string)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"Unhalt", "id":"3a16f20e", "signature":"Unhalt()"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"UnwrapToken", "id":"b6069401", "signature":"UnwrapToken(uint32,uint32,hash,uint32,address,string,uint256,string)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"UpdateWrapRequest", "id":"d4bb11c0", "signature":"UpdateWrapRequest(hash,string)"}
{"address":"z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d", "name":"WrapToken", "id":"61d224bc", "signature":"WrapToken(uint32,uint32,string)"}
{"address":"z1qxemdeddedxhtlcxxxxxxxxxxxxxxxxxygecvw", "name":"AllowProxyUnlock", "id":"57758f10", "signature":"AllowProxyUnlock()"}
{"address":"z1qxemdeddedxhtlcxxxxxxxxxxxxxxxxxygecvw", "name":"Create", "id":"5c7e7110", "signature":"Create(address,int64,uint8,uint8,bytes)"}
{"address":"z1qxemdeddedxhtlcxxxxxxxxxxxxxxxxxygecvw", "name":"DenyProxyUnlock", "id":"e17c39ed", "signature":"DenyProxyUnlock()"}
{"address":"z1qxemdeddedxhtlcxxxxxxxxxxxxxxxxxygecvw", "name":"Reclaim", "id":"7e003c8d", "signature":"Reclaim(hash)"}
{"address":"z1qxemdeddedxhtlcxxxxxxxxxxxxxxxxxygecvw", "name":"Unlock", "id":"d33791d3", "signature":"Unlock(hash,bytes)"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"BurnZnn", "id":"096b75a4", "signature":"BurnZnn(uint256)"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"CancelLiquidityStake", "id":"b8efc37c", "signature":"CancelLiquidityStake(hash)"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"ChangeAdministrator", "id":"4f6bef7c", "signature":"ChangeAdministrator(address)"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"CollectReward", "id":"af43d3f0", "signature":"CollectReward()"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"Donate", "id":"cb7f8b2a", "signature":"Donate()"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"Emergency", "id":"fa4ba15f", "signature":"Emergency()"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"Fund", "id":"912f3c3f", "signature":"Fund(uint256,uint256)"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"LiquidityStake", "id":"071fa116", "signature":"LiquidityStake(int64)"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"NominateGuardians", "id":"688ac608", "signature":"NominateGuardians(address[])"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"ProposeAdministrator", "id":"1ca313bd", "signature":"ProposeAdministrator(address)"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"SetAdditionalReward", "id":"a8fbfe56", "signature":"SetAdditionalReward(uint256,uint256)"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"SetIsHalted", "id":"4649fe91", "signature":"SetIsHalted(bool)"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"SetTokenTuple", "id":"f0ad68db", "signature":"SetTokenTuple(string[],uint32[],uint32[],uint256[])"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"UnlockLiquidityStakeEntries", "id":"616643ca", "signature":"UnlockLiquidityStakeEntries()"}
{"address":"z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae", "name":"Update", "id":"20093ea6", "signature":"Update()"}
{"address":"z1qxemdeddedxplasmaxxxxxxxxxxxxxxxxsctrp", "name":"CancelFuse", "id":"f9ca9dc3", "signature":"CancelFuse(hash)"}
{"address":"z1qxemdeddedxplasmaxxxxxxxxxxxxxxxxsctrp", "name":"Fuse", "id":"5ac942e8", "signature":"Fuse(address)"}
{"address":"z1qxemdeddedxplasmaxxxxxxxxxxxxxxxxsctrp", "name":"SetVariables", "id":"15db3894", "signature":"SetVariables(uint64,uint64,uint64,uint8,uint8)"}
{"address":"z1qxemdeddedxptlcxxxxxxxxxxxxxxxxx6lqady", "name":"Create", "id":"22cec8ee", "signature":"Create(int64,uint8,bytes,address)"}
{"address":"z1qxemdeddedxptlcxxxxxxxxxxxxxxxxx6lqady", "name":"CreateWithReclaimLock", "id":"589d760a", "signature":"CreateWithReclaimLock(int64,uint8,bytes,address,uint8,bytes)"}
{"address":"z1qxemdeddedxptlcxxxxxxxxxxxxxxxxx6lqady", "name":"ProxyUnlock", "id":"8bffc216", "signature":"ProxyUnlock(hash,address,bytes)"}
{"address":"z1qxemdeddedxptlcxxxxxxxxxxxxxxxxx6lqady", "name":"Reclaim", "id":"7e003c8d", "signature":"Reclaim(hash)"}
{"address":"z1qxemdeddedxptlcxxxxxxxxxxxxxxxxx6lqady", "name":"ReclaimWithSignature", "id":"985e594e", "signature":"ReclaimWithSignature(hash,bytes)"}
{"address":"z1qxemdeddedxptlcxxxxxxxxxxxxxxxxx6lqady", "name":"Unlock", "id":"d33791d3", "signature":"Unlock(hash,bytes)"}
{"address":"z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg", "name":"CollectReward", "id":"af43d3f0", "signature":"CollectReward()"}
{"address":"z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg", "name":"Delegate", "id":"7c2d5d6e", "signature":"Delegate(string)"}
{"address":"z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg", "name":"DepositQsr", "id":"d49577f4", "signature":"DepositQsr()"}
{"address":"z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg", "name":"Register", "id":"644de927", "signature":"Register(string,address,address,uint8,uint8)"}
{"address":"z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg", "name":"RegisterLegacy", "id":"e4588207", "signature":"RegisterLegacy(string,address,address,uint8,uint8,string,string)"}
{"address":"z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg", "name":"Revoke", "id":"95631306", "signature":"Revoke(string)"}
{"address":"z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg", "name":"Undelegate", "id":"7e8952c8", "signature":"Undelegate()"}
{"address":"z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg", "name":"Update", "id":"20093ea6", "signature":"Update()"}
{"address":"z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg", "name":"UpdatePillar", "id":"de0ae34b", "signature":"UpdatePillar(string,address,address,uint8,uint8)"}
{"address":"z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg", "name":"WithdrawQsr", "id":"b3d658fd", "signature":"WithdrawQsr()"}
{"address":"z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r", "name":"CollectReward", "id":"af43d3f0", "signature":"CollectReward()"}
{"address":"z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r", "name":"DepositQsr", "id":"d49577f4", "signature":"DepositQsr()"}
{"address":"z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r", "name":"Register", "id":"4dd23517", "signature":"Register()"}
{"address":"z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r", "name":"Revoke", "id":"58363e24", "signature":"Revoke()"}
{"address":"z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r", "name":"Update", "id":"20093ea6", "signature":"Update()"}
{"address":"z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r", "name":"WithdrawQsr", "id":"b3d658fd", "signature":"WithdrawQsr()"}
{"address":"z1qxemdeddedxsp0rkxxxxxxxxxxxxxxxx956u48", "name":"ActivateSpork", "id":"25c54e96", "signature":"ActivateSpork(hash)"}
{"address":"z1qxemdeddedxsp0rkxxxxxxxxxxxxxxxx956u48", "name":"CreateSpork", "id":"b602e311", "signature":"CreateSpork(string,string)"}
{"address":"z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62", "name":"Cancel", "id":"5a92fe32", "signature":"Cancel(hash)"}
{"address":"z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62", "name":"CollectReward", "id":"af43d3f0", "signature":"CollectReward()"}
{"address":"z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62", "name":"Stake", "id":"d802845a", "signature":"Stake(int64)"}
{"address":"z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62", "name":"Update", "id":"20093ea6", "signature":"Update()"}
{"address":"z1qxemdeddedxswapxxxxxxxxxxxxxxxxxxl4yww", "name":"RetrieveAssets", "id":"47f12c81", "signature":"RetrieveAssets(string,string)"}
{"address":"z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0", "name":"Burn", "id":"3395ab94", "signature":"Burn()"}
{"address":"z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0", "name":"IssueToken", "id":"bc410b91", "signature":"IssueToken(string,string,string,uint256,uint256,uint8,bool,bool,bool)"}
{"address":"z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0", "name":"Mint", "id":"cd70f9bc", "signature":"Mint(tokenStandard,uint256,address)"}
{"address":"z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0", "name":"UpdateToken", "id":"2a3cf32c", "signature":"UpdateToken(tokenStandard,address,bool,bool)"}
]"#;
        assert_eq!(got, EXPECTED);
    }

    /// 1:1 port of Go `vm/embedded/spork_ladder_test.go::TestSporkVariantKey_LegacySporksFormTheReleasedLadder`
    /// verifying all 32 spork combinations against the exact v0.0.9 released method tables and
    /// plasma costs.
    #[test]
    fn spork_variant_key_legacy_sporks_form_released_ladder() {
        const ORIGIN_METHODS: &str = "\
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 Donate 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae Donate 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae Update 52500
z1qxemdeddedxplasmaxxxxxxxxxxxxxxxxsctrp CancelFuse 73500
z1qxemdeddedxplasmaxxxxxxxxxxxxxxxxsctrp Fuse 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg CollectReward 126000
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Delegate 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg DepositQsr 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Register 105000
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg RegisterLegacy 105000
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Revoke 73500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Undelegate 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Update 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg UpdatePillar 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg WithdrawQsr 73500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r CollectReward 126000
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r DepositQsr 52500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r Register 52500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r Revoke 94500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r Update 52500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r WithdrawQsr 73500
z1qxemdeddedxsp0rkxxxxxxxxxxxxxxxx956u48 ActivateSpork 52500
z1qxemdeddedxsp0rkxxxxxxxxxxxxxxxx956u48 CreateSpork 52500
z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62 Cancel 73500
z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62 CollectReward 126000
z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62 Stake 52500
z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62 Update 52500
z1qxemdeddedxswapxxxxxxxxxxxxxxxxxxl4yww RetrieveAssets 94500
z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0 Burn 52500
z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0 IssueToken 73500
z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0 Mint 73500
z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0 UpdateToken 52500";

        const ACCEL_METHODS: &str = "\
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 AddPhase 52500
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 CreateProject 52500
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 Donate 52500
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 Update 73500
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 UpdatePhase 52500
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 VoteByName 52500
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 VoteByProdAddress 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae BurnZnn 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae Donate 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae Fund 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae Update 52500
z1qxemdeddedxplasmaxxxxxxxxxxxxxxxxsctrp CancelFuse 73500
z1qxemdeddedxplasmaxxxxxxxxxxxxxxxxsctrp Fuse 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg CollectReward 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Delegate 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg DepositQsr 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Register 105000
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg RegisterLegacy 105000
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Revoke 73500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Undelegate 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Update 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg UpdatePillar 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg WithdrawQsr 73500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r CollectReward 52500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r DepositQsr 52500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r Register 52500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r Revoke 94500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r Update 52500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r WithdrawQsr 73500
z1qxemdeddedxsp0rkxxxxxxxxxxxxxxxx956u48 ActivateSpork 52500
z1qxemdeddedxsp0rkxxxxxxxxxxxxxxxx956u48 CreateSpork 52500
z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62 Cancel 73500
z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62 CollectReward 52500
z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62 Stake 52500
z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62 Update 52500
z1qxemdeddedxswapxxxxxxxxxxxxxxxxxxl4yww RetrieveAssets 94500
z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0 Burn 52500
z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0 IssueToken 73500
z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0 Mint 73500
z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0 UpdateToken 52500";

        const BRIDGE_LIQ_METHODS: &str = "\
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 AddPhase 52500
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 CreateProject 52500
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 Donate 52500
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 Update 73500
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 UpdatePhase 52500
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 VoteByName 52500
z1qxemdeddedxaccelerat0rxxxxxxxxxxp4tk22 VoteByProdAddress 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d ChangeAdministrator 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d ChangeTssECDSAPubKey 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d Emergency 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d Halt 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d NominateGuardians 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d ProposeAdministrator 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d Redeem 73500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d RemoveNetwork 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d RemoveTokenPair 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d RevokeUnwrapRequest 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d SetAllowKeyGen 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d SetBridgeMetadata 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d SetNetwork 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d SetNetworkMetadata 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d SetOrchestratorInfo 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d SetTokenPair 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d Unhalt 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d UnwrapToken 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d UpdateWrapRequest 52500
z1qxemdeddedxdrydgexxxxxxxxxxxxxxxmqgr0d WrapToken 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae BurnZnn 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae CancelLiquidityStake 73500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae ChangeAdministrator 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae CollectReward 94500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae Donate 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae Emergency 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae Fund 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae LiquidityStake 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae NominateGuardians 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae ProposeAdministrator 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae SetAdditionalReward 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae SetIsHalted 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae SetTokenTuple 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae UnlockLiquidityStakeEntries 52500
z1qxemdeddedxlyquydytyxxxxxxxxxxxxflaaae Update 52500
z1qxemdeddedxplasmaxxxxxxxxxxxxxxxxsctrp CancelFuse 73500
z1qxemdeddedxplasmaxxxxxxxxxxxxxxxxsctrp Fuse 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg CollectReward 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Delegate 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg DepositQsr 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Register 105000
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg RegisterLegacy 105000
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Revoke 73500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Undelegate 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg Update 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg UpdatePillar 52500
z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg WithdrawQsr 73500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r CollectReward 52500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r DepositQsr 52500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r Register 52500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r Revoke 94500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r Update 52500
z1qxemdeddedxsentynelxxxxxxxxxxxxxwy0r2r WithdrawQsr 73500
z1qxemdeddedxsp0rkxxxxxxxxxxxxxxxx956u48 ActivateSpork 52500
z1qxemdeddedxsp0rkxxxxxxxxxxxxxxxx956u48 CreateSpork 52500
z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62 Cancel 73500
z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62 CollectReward 52500
z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62 Stake 52500
z1qxemdeddedxstakexxxxxxxxxxxxxxxxjv8v62 Update 52500
z1qxemdeddedxswapxxxxxxxxxxxxxxxxxxl4yww RetrieveAssets 94500
z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0 Burn 52500
z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0 IssueToken 73500
z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0 Mint 73500
z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0 UpdateToken 52500";

        let htlc_extra = [
            "z1qxemdeddedxhtlcxxxxxxxxxxxxxxxxxygecvw AllowProxyUnlock 52500",
            "z1qxemdeddedxhtlcxxxxxxxxxxxxxxxxxygecvw Create 52500",
            "z1qxemdeddedxhtlcxxxxxxxxxxxxxxxxxygecvw DenyProxyUnlock 52500",
            "z1qxemdeddedxhtlcxxxxxxxxxxxxxxxxxygecvw Reclaim 73500",
            "z1qxemdeddedxhtlcxxxxxxxxxxxxxxxxxygecvw Unlock 73500",
        ];
        let mut htlc_lines: Vec<String> = BRIDGE_LIQ_METHODS
            .lines()
            .map(ToOwned::to_owned)
            .chain(htlc_extra.into_iter().map(ToOwned::to_owned))
            .collect();
        htlc_lines.sort();
        let htlc_methods = htlc_lines.join("\n");

        let set_vars_prefix = format!("{PLASMA_CONTRACT} {SET_VARIABLES_METHOD_NAME} ");
        let ptlc_prefix = format!("{PTLC_CONTRACT} ");

        for key in 0u8..32 {
            let ctx = SporkTestContext {
                params: Arc::new(ProtocolParams::default()),
                accelerator: key & 1 != 0,
                bridge_and_liquidity: key & 2 != 0,
                htlc: key & 4 != 0,
                dynamic_plasma: key & 8 != 0,
                ptlc: key & 16 != 0,
            };
            let table = &variants()[spork_variant_key(&ctx).unwrap()];
            let mut lines: Vec<String> = Vec::new();
            for (addr, contract) in table {
                for (name, method) in &contract.methods {
                    let plasma = method.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap();
                    lines.push(format!("{addr} {name} {plasma}"));
                }
            }
            lines.sort();

            let mut legacy = Vec::new();
            let mut has_set_variables = false;
            let mut ptlc_methods = 0usize;
            for line in lines {
                if line.starts_with(&set_vars_prefix) {
                    has_set_variables = true;
                } else if line.starts_with(&ptlc_prefix) {
                    ptlc_methods += 1;
                } else {
                    legacy.push(line);
                }
            }

            let expected = if ctx.htlc {
                htlc_methods.as_str()
            } else if ctx.bridge_and_liquidity {
                BRIDGE_LIQ_METHODS
            } else if ctx.accelerator {
                ACCEL_METHODS
            } else {
                ORIGIN_METHODS
            };

            assert_eq!(
                legacy.join("\n"),
                expected,
                "mismatch at spork key={key:#04x}"
            );
            assert_eq!(has_set_variables, ctx.dynamic_plasma, "key={key:#04x}");
            assert_eq!(ptlc_methods, if ctx.ptlc { 6 } else { 0 }, "key={key:#04x}");
        }
    }

    /// 1:1 port of Go `vm/embedded/spork_ladder_test.go::TestGetEmbeddedMethod_HtlcSporkBringsBridgeAndLiquidity`.
    #[test]
    fn get_embedded_method_htlc_spork_brings_bridge_and_liquidity() {
        let ctx = SporkTestContext {
            params: Arc::new(ProtocolParams::default()),
            accelerator: true,
            bridge_and_liquidity: false,
            htlc: true,
            dynamic_plasma: false,
            ptlc: false,
        };

        let collect = get_embedded_method(
            &ctx,
            LIQUIDITY_CONTRACT,
            &ABI_LIQUIDITY.pack_method_panic(COLLECT_REWARD_METHOD_NAME, &[]),
        )
        .unwrap();
        assert_eq!(
            collect.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_w_double_withdraw
        );

        assert!(get_embedded_method(
            &ctx,
            BRIDGE_CONTRACT,
            &ABI_BRIDGE.pack_method_panic(EMERGENCY_METHOD_NAME, &[]),
        )
        .is_ok());

        assert!(get_embedded_method(
            &ctx,
            LIQUIDITY_CONTRACT,
            &ABI_LIQUIDITY.pack_method_panic(UPDATE_METHOD_NAME, &[]),
        )
        .is_ok());

        // HTLC alone (even without Accelerator bit set) still exposes Accelerator.Update.
        let htlc_only = SporkTestContext {
            params: Arc::new(ProtocolParams::default()),
            accelerator: false,
            bridge_and_liquidity: false,
            htlc: true,
            dynamic_plasma: false,
            ptlc: false,
        };
        assert!(get_embedded_method(
            &htlc_only,
            ACCELERATOR_CONTRACT,
            &ABI_ACCELERATOR.pack_method_panic(UPDATE_METHOD_NAME, &[]),
        )
        .is_ok());

        // CheckNoTrailingBytes sees BridgeContract under HTLC-only ladder.
        let mut data = ABI_BRIDGE.pack_method_panic(EMERGENCY_METHOD_NAME, &[]);
        data.push(0);
        assert!(check_no_trailing_bytes(&ctx, BRIDGE_CONTRACT, &data)
            .unwrap_err()
            .is_vm_error(VmError::AbDataTrailingBytes));
    }

    /// 1:1 port of Go `vm/embedded/check_trailing_bytes_test.go`.
    #[test]
    fn check_no_trailing_bytes_all_cases() {
        let ctx = SporkTestContext::all_enforced(true);
        let beneficiary = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let clean = ABI_PLASMA.pack_method_panic(FUSE_METHOD_NAME, &[beneficiary.into()]);

        // Clean canonical data
        assert!(check_no_trailing_bytes(&ctx, PLASMA_CONTRACT, &clean).is_ok());

        // 1 trailing byte
        let mut plus_one = clean.clone();
        plus_one.push(0x00);
        assert!(check_no_trailing_bytes(&ctx, PLASMA_CONTRACT, &plus_one)
            .unwrap_err()
            .is_vm_error(VmError::AbDataTrailingBytes));

        // 1 MiB trailing bytes
        let mut plus_mib = clean;
        plus_mib.extend(std::iter::repeat_n(0u8, 1 << 20));
        assert!(check_no_trailing_bytes(&ctx, PLASMA_CONTRACT, &plus_mib)
            .unwrap_err()
            .is_vm_error(VmError::AbDataTrailingBytes));

        // Non-embedded address
        assert!(check_no_trailing_bytes(&ctx, beneficiary, b"any data").is_ok());

        // Short data <= 4 bytes
        assert!(check_no_trailing_bytes(&ctx, PLASMA_CONTRACT, &[0x01, 0x02]).is_ok());

        // Unknown selector
        let mut bad_sel = vec![0xde, 0xad, 0xbe, 0xef];
        bad_sel.extend_from_slice(&[0u8; 32]);
        assert!(check_no_trailing_bytes(&ctx, PLASMA_CONTRACT, &bad_sel).is_ok());
    }

    /// 1:1 port of Go `vm/embedded/ptlc_reclaim_methods_test.go::TestPtlcReclaimLockMethodsBehindPtlcSpork`.
    #[test]
    fn ptlc_reclaim_lock_methods_behind_ptlc_spork() {
        let calls = [
            (
                CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME,
                ABI_PTLC.pack_method_panic(
                    CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME,
                    &[
                        1_000i64.into(),
                        POINT_TYPE_ED25519.into(),
                        AbiValue::Bytes(vec![1u8; 32]),
                        Address::ZERO.into(),
                        POINT_TYPE_ED25519.into(),
                        AbiValue::Bytes(vec![2u8; 32]),
                    ],
                ),
            ),
            (
                RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME,
                ABI_PTLC.pack_method_panic(
                    RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME,
                    &[Hash::new(b"id").into(), AbiValue::Bytes(vec![3u8; 64])],
                ),
            ),
        ];

        let mut pre = SporkTestContext::all_enforced(true);
        pre.ptlc = false;
        let post = SporkTestContext::all_enforced(true);

        for (name, data) in calls {
            assert!(
                get_embedded_method(&pre, PTLC_CONTRACT, &data)
                    .err()
                    .is_some_and(|e| e.is_vm_error(VmError::ContractDoesntExist)),
                "{name} before PTLC spork"
            );
            let method = get_embedded_method(&post, PTLC_CONTRACT, &data)
                .unwrap_or_else(|e| panic!("{name} after PTLC spork: {e}"));
            assert!(method.get_plasma(&ALPHANET_PLASMA_TABLE).is_ok());

            assert!(
                check_no_trailing_bytes(&post, PTLC_CONTRACT, &data).is_ok(),
                "{name} clean"
            );
            let mut trailing = data.clone();
            trailing.push(0);
            assert!(
                check_no_trailing_bytes(&post, PTLC_CONTRACT, &trailing)
                    .unwrap_err()
                    .is_vm_error(VmError::AbDataTrailingBytes),
                "{name} trailing byte"
            );
        }

        // Verify ABI_PTLC has 6 methods
        assert_eq!(definition::ABI_PTLC.methods.len(), 6);
    }
}
