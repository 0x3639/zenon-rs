//! O(1) `save()` / O(Δ) `reset()` / `done()` checkpoint lifecycle for typestate VM contexts
//! (`vm/vm_context/lifecycle.go`) backed directly by [`zenon_store::FlatOverlay`].

use zenon_common::types::Hash;
use zenon_store::Patch;

use super::account_context::{EmbeddedVmCtx, GenesisVmCtx, UserVmCtx};

macro_rules! impl_lifecycle_methods {
    ($($ty:ident),+ $(,)?) => {
        $(
            impl $ty<'_> {
                /// Records an O(1) checkpoint on the account overlay (`Save`).
                #[inline]
                pub fn save(&mut self) {
                    self.overlay.save();
                }

                /// Discards changes made since [`Self::save`] (`O(Δ)`). Without an active
                /// checkpoint this is a strict no-op (`Reset`).
                #[inline]
                pub fn reset(&mut self) {
                    self.overlay.reset();
                }

                /// Commits changes made since [`Self::save`] into the overlay and clears the
                /// checkpoint. Without an active checkpoint this is a strict no-op (`Done`).
                #[inline]
                pub fn done(&mut self) {
                    self.overlay.done();
                }

                /// Returns `true` if a [`Self::save`] checkpoint is currently active.
                #[inline]
                #[must_use]
                pub const fn has_checkpoint(&self) -> bool {
                    self.overlay.has_checkpoint()
                }

                /// Materializes sorted active overlay mutations as a [`Patch`].
                #[inline]
                pub fn changes(&mut self) -> Patch {
                    self.overlay.into_sorted_patch()
                }

                /// Streams exact `SHA3_256(Patch::dump())` over active overlay mutations (`0` dump allocs).
                #[inline]
                pub fn changes_hash(&mut self) -> Hash {
                    self.overlay.stream_changes_hash()
                }
            }
        )+
    };
}

impl_lifecycle_methods!(UserVmCtx, EmbeddedVmCtx, GenesisVmCtx);

#[cfg(test)]
mod tests {
    use zenon_common::math::U256;
    use zenon_common::types::{TOKEN_CONTRACT, ZNN_TOKEN_STANDARD};

    use crate::vm_context::{new_genesis_account_context, GenesisVmCtx};

    fn expect_balance(ctx: &GenesisVmCtx<'_>, want: u64) {
        let b = ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap();
        assert_eq!(b, U256::from_u64(want));
    }

    /// 1:1 port of Go `TestReset_BeforeSaveKeepsTheLiveStore`.
    #[test]
    fn reset_before_save_keeps_the_live_store() {
        let mut ctx = new_genesis_account_context(TOKEN_CONTRACT);
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(5))
            .unwrap();

        ctx.reset();
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(1))
            .unwrap();
        expect_balance(&ctx, 6);

        // The normal cycle still works on the same context afterwards.
        ctx.save();
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(10))
            .unwrap();
        expect_balance(&ctx, 16);
        ctx.reset();
        expect_balance(&ctx, 6);

        ctx.save();
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(2))
            .unwrap();
        ctx.done();
        expect_balance(&ctx, 8);
    }

    /// 1:1 port of Go `TestDone_BeforeSaveKeepsTheLiveStore`.
    #[test]
    fn done_before_save_keeps_the_live_store() {
        let mut ctx = new_genesis_account_context(TOKEN_CONTRACT);
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(3))
            .unwrap();
        ctx.done();
        expect_balance(&ctx, 3);
    }

    /// 1:1 port of Go `TestReset_TwiceKeepsTheRestoredStore`.
    #[test]
    fn reset_twice_keeps_the_restored_store() {
        let mut ctx = new_genesis_account_context(TOKEN_CONTRACT);
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(4))
            .unwrap();
        ctx.save();
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(1))
            .unwrap();
        ctx.reset();
        ctx.reset();
        ctx.done();
        expect_balance(&ctx, 4);
    }
}
