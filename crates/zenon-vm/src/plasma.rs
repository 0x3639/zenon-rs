//! Account-block plasma calculation and available-plasma accounting (`vm/plasma.go`).
//!
//! 1:1 port of Go `vm/plasma.go`, `vm/plasma_test.go`, and `vm/plasma_embedded_test.go`,
//! using stack-only `I512` / `U256` arithmetic (`docs/NUMERIC_BOUNDS.md`, zero `BigInt`).

use std::sync::Arc;

use zenon_abi::constants::{
    VmError, AB_BYTE_DATA_PLASMA, ACCOUNT_BLOCK_BASE_PLASMA, ALPHANET_PLASMA_TABLE,
    MAX_DATA_LENGTH, MAX_FUSION_PLASMA_FOR_ACCOUNT,
};
use zenon_chain::account::AccountStore;
use zenon_chain::store::CacheReader;
use zenon_chain::Chain;
use zenon_common::math::{I512, U256};
use zenon_common::params::ProtocolParams;
use zenon_common::storage::KvRead;
use zenon_common::types::is_embedded_address;
use zenon_nom::AccountBlock;
use zenon_pow::dp;

use crate::embedded;
use crate::error::{ExecError, VmExecError, VmResult};
use crate::verifier::VerifierError;
use crate::vm_context::{PlasmaVmCtx, SporkQuery};

/// Byte length of the 4-byte ABI method selector prefixing embedded-contract send data.
const EMBEDDED_SELECTOR_LENGTH: usize = 4;

/// Pre-Dynamic-Plasma conversion from required PoW plasma to difficulty
/// (`vm.GetDifficultyForPlasma`).
#[inline]
pub fn get_difficulty_for_plasma(required_plasma: u64) -> Result<u64, VmError> {
    dp::pre_dp::get_difficulty_for_plasma(required_plasma)
}

/// Pre-Dynamic-Plasma inverse of [`get_difficulty_for_plasma`] (`vm.DifficultyToPlasma`).
#[inline]
pub const fn difficulty_to_plasma(difficulty: u64) -> u64 {
    dp::pre_dp::difficulty_to_plasma(difficulty)
}

/// Pre-Dynamic-Plasma conversion from fused QSR (smallest units) to plasma capacity
/// (`vm.FussedAmountToPlasma`).
#[inline]
pub fn fussed_amount_to_plasma(amount: &I512) -> u64 {
    dp::pre_dp::fused_amount_to_plasma(amount)
}

#[inline]
fn available_plasma_inner<S: KvRead>(
    cache: &dyn CacheReader,
    account: &AccountStore<S>,
    fused_to_plasma: fn(&I512) -> u64,
    cap: u64,
) -> VmResult<u64> {
    let address = account.address();
    let committed: U256 = cache.get_chain_plasma(address)?;
    let fused: U256 = cache.get_stake_beneficial_amount(address)?;
    let uncommitted: U256 = account.get_chain_plasma()?;

    let fused_i512 = I512::from_uint(fused.widen::<8>());
    let fused_plasma = I512::from_u64(fused_to_plasma(&fused_i512));
    let committed_i512 = I512::from_uint(committed.widen::<8>());
    let uncommitted_i512 = I512::from_uint(uncommitted.widen::<8>());

    let answer = fused_plasma
        .checked_add(committed_i512)
        .and_then(|s| s.checked_sub(uncommitted_i512))
        .ok_or_else(|| VmExecError::vm_panic("available plasma arithmetic overflow"))?;
    // The account has used more than its fused QSR allows since some of that was cancelled.
    if answer.is_negative() {
        return Ok(0);
    }
    if answer > I512::from_u64(cap) {
        Ok(cap)
    } else {
        Ok(answer.low_u64())
    }
}

/// Returns the total amount of plasma available to `account` pre-`DynamicPlasmaSpork`, taking
/// into consideration plasma consumed by unconfirmed blocks (`vm.AvailablePlasma`).
pub fn available_plasma<S: KvRead>(
    cache: &dyn CacheReader,
    account: &AccountStore<S>,
) -> VmResult<u64> {
    available_plasma_inner(
        cache,
        account,
        fussed_amount_to_plasma,
        MAX_FUSION_PLASMA_FOR_ACCOUNT,
    )
}

/// Returns the total amount of plasma available to `account` once `DynamicPlasmaSpork` is
/// enforced (`vm.AvailablePlasmaV2`).
pub fn available_plasma_v2<S: KvRead>(
    cache: &dyn CacheReader,
    account: &AccountStore<S>,
) -> VmResult<u64> {
    available_plasma_inner(
        cache,
        account,
        dp::fused_amount_to_plasma,
        dp::MAX_FUSION_PLASMA_FOR_ACCOUNT,
    )
}

/// Recomputes an account block's base plasma from its hash-committed fields using the VM
/// apply-time cache store at `block.momentum_acknowledged` and default [`ProtocolParams`]
/// (`vm.CanonicalBasePlasma`).
pub fn canonical_base_plasma(c: &Chain, block: &AccountBlock) -> VmResult<u64> {
    canonical_base_plasma_with_params(c, block, Arc::new(ProtocolParams::default()))
}

/// Parameterized variant of [`canonical_base_plasma`] threading per-instance [`ProtocolParams`].
pub fn canonical_base_plasma_with_params(
    c: &Chain,
    block: &AccountBlock,
    params: Arc<ProtocolParams>,
) -> VmResult<u64> {
    let Some(cache_store) = c.get_cache_store(block.momentum_acknowledged) else {
        return Err(VmExecError::internal(format!(
            "can't find cacheStore for {:?}",
            block.momentum_acknowledged
        )));
    };
    let context = PlasmaVmCtx::new(cache_store, params);
    get_base_plasma_for_account_block(&context, block)
}

/// Calculates the smallest plasma required for `block` (`vm.GetBasePlasmaForAccountBlock`).
pub fn get_base_plasma_for_account_block(
    context: &(impl SporkQuery + ?Sized),
    block: &AccountBlock,
) -> VmResult<u64> {
    if is_embedded_address(block.address) {
        return Ok(0);
    }
    if block.is_receive_block() {
        return Ok(ACCOUNT_BLOCK_BASE_PLASMA);
    }
    match embedded::get_embedded_method(context, block.to_address, &block.data) {
        Err(ExecError::Revert(VmError::NotContractAddress)) => {
            if block.data.len() > MAX_DATA_LENGTH {
                return Err(VmExecError::Verifier(VerifierError::AbDataTooBig));
            }
            Ok((block.data.len() as u64) * AB_BYTE_DATA_PLASMA + ACCOUNT_BLOCK_BASE_PLASMA)
        }
        Err(err) => Err(VmExecError::Exec(err)),
        Ok(method) => {
            let tier = method.get_plasma(&ALPHANET_PLASMA_TABLE)?;
            if context.is_dynamic_plasma_spork_enforced()? {
                embedded_send_base_plasma(tier, block.data.len())
            } else {
                Ok(tier)
            }
        }
    }
}

/// Base plasma of a send to an embedded contract once `DynamicPlasmaSpork` is enforced
/// (`vm.EmbeddedSendBasePlasma`).
pub fn embedded_send_base_plasma(tier: u64, data_length: usize) -> VmResult<u64> {
    if data_length > MAX_DATA_LENGTH {
        return Err(VmExecError::Verifier(VerifierError::AbDataTooBig));
    }
    if data_length <= EMBEDDED_SELECTOR_LENGTH {
        return Ok(tier);
    }
    Ok(tier.saturating_add(
        ((data_length - EMBEDDED_SELECTOR_LENGTH) as u64).saturating_mul(AB_BYTE_DATA_PLASMA),
    ))
}

#[cfg(test)]
mod tests {
    use zenon_abi::constants::{
        AB_BYTE_DATA_PLASMA, ALPHANET_PLASMA_TABLE, EMBEDDED_SIMPLE_PLASMA, MAX_DATA_LENGTH,
    };
    use zenon_chain::ChainError;
    use zenon_common::storage::MemKv;
    use zenon_common::types::{Address, HashHeight, ImplementedSpork};

    use super::*;

    /// 1:1 port of Go `vm/plasma_test.go::TestGetDifficultyForPlasma`.
    #[test]
    fn get_difficulty_for_plasma_matches_go() {
        assert_eq!(get_difficulty_for_plasma(21_000 * 9 / 2), Ok(141_750_000));
        assert_eq!(
            get_difficulty_for_plasma(ALPHANET_PLASMA_TABLE.embedded_simple),
            Ok(78_750_000)
        );
        assert_eq!(
            get_difficulty_for_plasma(ALPHANET_PLASMA_TABLE.embedded_w_withdraw),
            Ok(110_250_000)
        );
        assert_eq!(
            get_difficulty_for_plasma(ALPHANET_PLASMA_TABLE.embedded_w_double_withdraw),
            Ok(141_750_000)
        );
    }

    /// 1:1 port of Go `vm/plasma_embedded_test.go::TestEmbeddedSendBasePlasma`.
    #[test]
    fn embedded_send_base_plasma_matches_go() {
        const TIER: u64 = EMBEDDED_SIMPLE_PLASMA;
        let cases: &[(usize, Result<u64, VerifierError>)] = &[
            (0, Ok(TIER)),
            (4, Ok(TIER)),
            (5, Ok(TIER + AB_BYTE_DATA_PLASMA)),
            (4 + 32, Ok(TIER + 32 * AB_BYTE_DATA_PLASMA)),
            (
                MAX_DATA_LENGTH,
                Ok(TIER + ((MAX_DATA_LENGTH - 4) as u64) * AB_BYTE_DATA_PLASMA),
            ),
            (MAX_DATA_LENGTH + 1, Err(VerifierError::AbDataTooBig)),
        ];
        for &(data_len, ref expected) in cases {
            let got = embedded_send_base_plasma(TIER, data_len);
            match (got, expected) {
                (Ok(v), Ok(w)) => assert_eq!(v, *w, "data_len={data_len}"),
                (Err(VmExecError::Verifier(e)), Err(w)) => {
                    assert_eq!(e, *w, "data_len={data_len}")
                }
                (other, want) => panic!("data_len={data_len}: got {other:?}, want {want:?}"),
            }
        }
        // Regression (#222 #3): saturating arithmetic avoids overflow panic on extreme tier.
        assert_eq!(embedded_send_base_plasma(u64::MAX, 100).unwrap(), u64::MAX);
    }

    struct StubCache {
        fused: U256,
        committed_plasma: U256,
    }

    impl CacheReader for StubCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }

        fn get_stake_beneficial_amount(&self, _: Address) -> Result<U256, ChainError> {
            Ok(self.fused)
        }

        fn get_chain_plasma(&self, _: Address) -> Result<U256, ChainError> {
            Ok(self.committed_plasma)
        }

        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(false)
        }
    }

    #[test]
    fn available_plasma_v1_and_v2_accounting_and_clamping() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let mut account = AccountStore::new(addr, MemKv::new());
        account.add_chain_plasma(1_000).unwrap();

        // 10 QSR = 10 * 10^8 -> pre-DP fused plasma = 21_000
        let cache = StubCache {
            fused: U256::from_u64(10u64 * 100_000_000u64),
            committed_plasma: U256::from_u64(200),
        };
        assert_eq!(available_plasma(&cache, &account).unwrap(), 20_200);
        // V2: 10 QSR -> dp::fused_amount_to_plasma + 200 - 1000
        let v2_expected =
            dp::fused_amount_to_plasma(&I512::from_uint(cache.fused.widen::<8>())) + 200 - 1_000;
        assert_eq!(available_plasma_v2(&cache, &account).unwrap(), v2_expected);

        // Huge fused QSR + committed > uncommitted clamps to MAX_FUSION_PLASMA_FOR_ACCOUNT (v1)
        // and dp::MAX_FUSION_PLASMA_FOR_ACCOUNT (v2).
        let huge_cache = StubCache {
            fused: U256::from_u128(1_000_000_000u128 * 100_000_000u128),
            committed_plasma: U256::from_u64(5_000),
        };
        assert_eq!(
            available_plasma(&huge_cache, &account).unwrap(),
            MAX_FUSION_PLASMA_FOR_ACCOUNT
        );
        assert_eq!(
            available_plasma_v2(&huge_cache, &account).unwrap(),
            dp::MAX_FUSION_PLASMA_FOR_ACCOUNT
        );

        // Uncommitted > fused + committed: nothing is left (go-zenon-v1 `AvailableFusionPlasma`).
        let neg_cache = StubCache {
            fused: U256::ZERO,
            committed_plasma: U256::ZERO,
        };
        assert_eq!(available_plasma(&neg_cache, &account).unwrap(), 0);
        assert_eq!(available_plasma_v2(&neg_cache, &account).unwrap(), 0);
    }
}
