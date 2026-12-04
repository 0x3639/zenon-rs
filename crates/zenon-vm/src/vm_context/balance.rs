//! Checked `U256` balance credit/debit arithmetic for typestate VM contexts
//! (`vm/vm_context/balance.go`, `docs/DEAL_WITH_ERR_LEDGER.md` §2.1).
//!
//! Zero `deal_with_err`, zero `BigInt`: `SubBalance` underflow and unexpected `U256` overflow
//! return `Err(ExecError::VmRunPanic(...))` rather than panicking or reverting to status-2.

use std::collections::HashMap;

use zenon_chain::account::AccountStore;
use zenon_common::math::U256;
use zenon_common::types::{Address, ZenonTokenStandard};
use zenon_store::FlatOverlay;

use crate::error::{ExecError, ExecResult};

use super::account_context::{EmbeddedVmCtx, GenesisVmCtx, UserVmCtx};

/// Credits `amount` of `ts` to `address`'s account balance in `overlay` (`AddBalance`).
pub(super) fn overlay_add_balance(
    address: Address,
    overlay: &mut FlatOverlay<'_>,
    ts: &ZenonTokenStandard,
    amount: U256,
) -> ExecResult<()> {
    let mut store = AccountStore::new(address, overlay);
    let current = store.get_balance(*ts).map_err(ExecError::from_dwe_chain)?;
    let next = current
        .checked_add(amount)
        .ok_or_else(|| ExecError::vm_panic("balance overflow after add"))?;
    store
        .set_balance(*ts, next)
        .map_err(ExecError::from_dwe_chain)
}

/// Debits `amount` of `ts` from `address`'s account balance in `overlay` (`SubBalance`).
///
/// Underflow returns `Err(ExecError::VmRunPanic("negative balance after sub"))` per
/// `docs/DEAL_WITH_ERR_LEDGER.md` §2.1 (never `Revert`, never `FatalStore`).
pub(super) fn overlay_sub_balance(
    address: Address,
    overlay: &mut FlatOverlay<'_>,
    ts: &ZenonTokenStandard,
    amount: U256,
) -> ExecResult<()> {
    let mut store = AccountStore::new(address, overlay);
    let current = store.get_balance(*ts).map_err(ExecError::from_dwe_chain)?;
    let Some(next) = current.checked_sub(amount) else {
        return Err(ExecError::vm_panic("negative balance after sub"));
    };
    store
        .set_balance(*ts, next)
        .map_err(ExecError::from_dwe_chain)
}

macro_rules! impl_balance_methods {
    ($($ty:ident),+ $(,)?) => {
        $(
            impl $ty<'_> {
                /// Returns the balance of `zts` (`U256::ZERO` if absent).
                #[inline]
                pub fn get_balance(&self, zts: ZenonTokenStandard) -> ExecResult<U256> {
                    self.account_store()
                        .get_balance(zts)
                        .map_err(ExecError::from_dwe_chain)
                }

                /// Sets the balance of `zts` directly (32-byte BE encoding).
                #[inline]
                pub fn set_balance(
                    &mut self,
                    zts: ZenonTokenStandard,
                    balance: U256,
                ) -> ExecResult<()> {
                    self.account_store_mut()
                        .set_balance(zts, balance)
                        .map_err(ExecError::from_dwe_chain)
                }

                /// Returns all recorded `(zts -> balance)` entries for this account.
                #[inline]
                pub fn get_balance_map(&self) -> ExecResult<HashMap<ZenonTokenStandard, U256>> {
                    self.account_store()
                        .get_balance_map()
                        .map_err(ExecError::from_dwe_chain)
                }

                /// Credits `amount` of `ts` to this account's balance (`AddBalance`).
                #[inline]
                pub fn add_balance(
                    &mut self,
                    ts: &ZenonTokenStandard,
                    amount: U256,
                ) -> ExecResult<()> {
                    overlay_add_balance(self.address, &mut self.overlay, ts, amount)
                }

                /// Debits `amount` of `ts` from this account's balance (`SubBalance`).
                ///
                /// Returns `Err(ExecError::VmRunPanic("negative balance after sub"))` on underflow.
                #[inline]
                pub fn sub_balance(
                    &mut self,
                    ts: &ZenonTokenStandard,
                    amount: U256,
                ) -> ExecResult<()> {
                    overlay_sub_balance(self.address, &mut self.overlay, ts, amount)
                }
            }
        )+
    };
}

impl_balance_methods!(UserVmCtx, EmbeddedVmCtx, GenesisVmCtx);

#[cfg(test)]
mod tests {
    use zenon_common::math::U256;
    use zenon_common::types::{TOKEN_CONTRACT, ZNN_TOKEN_STANDARD};

    use crate::error::VmError;
    use crate::vm_context::new_genesis_account_context;

    #[test]
    fn add_and_sub_balance_work() {
        let mut ctx = new_genesis_account_context(TOKEN_CONTRACT);
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(100))
            .unwrap();
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            U256::from_u64(100)
        );
        ctx.sub_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(40))
            .unwrap();
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            U256::from_u64(60)
        );
        ctx.sub_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(60))
            .unwrap();
        assert_eq!(ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(), U256::ZERO);
    }

    #[test]
    fn sub_balance_underflow_returns_vm_run_panic() {
        let mut ctx = new_genesis_account_context(TOKEN_CONTRACT);
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(10))
            .unwrap();
        let err = ctx
            .sub_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(11))
            .unwrap_err();
        assert!(err.is_vm_run_panic());
        assert!(err.is_vm_error(VmError::VmRunPanic));
        assert!(
            err.to_string().contains("negative balance after sub"),
            "unexpected error: {err}"
        );
    }
}
