//! Snapshot/rollback lifecycle for [`AccountVmContextImpl`] (`vm/vm_context/lifecycle.go`).

use zenon_common::errors::deal_with_err;

use super::account_context::AccountVmContextImpl;

impl AccountVmContextImpl {
    /// Opens a copy-on-write snapshot window (`Save`).
    pub(super) fn lifecycle_save(&mut self) {
        let current = self
            .account
            .take()
            .expect("account vm context has no account store");
        let snapshot = current.snapshot();
        self.account_store_snapshot = Some(current);
        self.account = Some(snapshot);
    }

    /// Discards the changes made since [`Self::lifecycle_save`]. Without a snapshot there is
    /// nothing to discard and the live store stays in place (`Reset`).
    pub(super) fn lifecycle_reset(&mut self) {
        let Some(saved) = self.account_store_snapshot.take() else {
            return;
        };
        self.account = Some(saved);
    }

    /// Applies the changes made since [`Self::lifecycle_save`] to the store `save` replaced.
    /// Without a snapshot the changes are already in the live store (`Done`).
    pub(super) fn lifecycle_done(&mut self) {
        let Some(saved) = self.account_store_snapshot.take() else {
            return;
        };
        let overlay = self
            .account
            .take()
            .expect("account vm context has no account store");
        let changes = overlay.changes().unwrap_or_default();
        self.account = Some(saved);
        deal_with_err(self.account_ref().apply(&changes));
    }
}

#[cfg(test)]
mod tests {
    use num_bigint::BigInt;
    use zenon_common::types::{TOKEN_CONTRACT, ZNN_TOKEN_STANDARD};

    use crate::vm_context::{new_genesis_account_context, AccountVmContext};

    fn expect_balance(ctx: &dyn AccountVmContext, want: i64) {
        let b = ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap();
        assert_eq!(b, BigInt::from(want));
    }

    /// 1:1 port of Go `TestReset_BeforeSaveKeepsTheLiveStore`.
    #[test]
    fn reset_before_save_keeps_the_live_store() {
        let mut ctx = new_genesis_account_context(TOKEN_CONTRACT);
        ctx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(5));

        ctx.reset();
        ctx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(1));
        expect_balance(&ctx, 6);

        // The normal cycle still works on the same context afterwards.
        ctx.save();
        ctx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(10));
        expect_balance(&ctx, 16);
        ctx.reset();
        expect_balance(&ctx, 6);

        ctx.save();
        ctx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(2));
        ctx.done();
        expect_balance(&ctx, 8);
    }

    /// 1:1 port of Go `TestDone_BeforeSaveKeepsTheLiveStore`.
    #[test]
    fn done_before_save_keeps_the_live_store() {
        let mut ctx = new_genesis_account_context(TOKEN_CONTRACT);
        ctx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(3));
        ctx.done();
        expect_balance(&ctx, 3);
    }

    /// 1:1 port of Go `TestReset_TwiceKeepsTheRestoredStore`.
    #[test]
    fn reset_twice_keeps_the_restored_store() {
        let mut ctx = new_genesis_account_context(TOKEN_CONTRACT);
        ctx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(4));
        ctx.save();
        ctx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(1));
        ctx.reset();
        ctx.reset();
        ctx.done();
        expect_balance(&ctx, 4);
    }
}
