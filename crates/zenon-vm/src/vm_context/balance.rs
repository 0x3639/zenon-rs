//! Balance credit/debit arithmetic for [`AccountVmContextImpl`] (`vm/vm_context/balance.go`).

use num_bigint::BigInt;
use zenon_chain::store::Account;
use zenon_common::errors::deal_with_err;
use zenon_common::types::ZenonTokenStandard;

use super::account_context::AccountVmContextImpl;

impl AccountVmContextImpl {
    pub(super) fn balance_add(&self, ts: &ZenonTokenStandard, amount: &BigInt) {
        let mut b = deal_with_err(self.get_balance(*ts));
        b += amount;
        deal_with_err(self.set_balance(*ts, &b));
    }

    pub(super) fn balance_sub(&self, ts: &ZenonTokenStandard, amount: &BigInt) {
        let mut b = deal_with_err(self.get_balance(*ts));
        if &b >= amount {
            b -= amount;
            deal_with_err(self.set_balance(*ts, &b));
        } else {
            panic!("negative balance after sub");
        }
    }
}

#[cfg(test)]
mod tests {
    use num_bigint::BigInt;
    use zenon_chain::store::Account;
    use zenon_common::types::{TOKEN_CONTRACT, ZNN_TOKEN_STANDARD};

    use crate::vm_context::{new_genesis_account_context, AccountVmContext};

    #[test]
    fn add_and_sub_balance_work() {
        let ctx = new_genesis_account_context(TOKEN_CONTRACT);
        ctx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(100));
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            BigInt::from(100)
        );
        ctx.sub_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(40));
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            BigInt::from(60)
        );
        ctx.sub_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(60));
        assert_eq!(ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(), BigInt::ZERO);
    }

    #[test]
    #[should_panic(expected = "negative balance after sub")]
    fn sub_balance_panics_on_underflow() {
        let ctx = new_genesis_account_context(TOKEN_CONTRACT);
        ctx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(10));
        ctx.sub_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(11));
    }
}
