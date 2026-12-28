//! Mock Zenon node test harness interface (`zenon/mock/interfaces.go`).

use zenon_common::errors::Expecter;
use zenon_common::types::{AccountHeader, Address, ZenonTokenStandard};
use zenon_nom::AccountBlock;

use crate::zenon::interfaces::Zenon;

/// Test harness interface exposed by `NewMockZenon` (`mock.MockZenon`).
///
/// Embeds [`Zenon`] and adds deterministic momentum production, account-block generation &
/// insertion helpers, embedded-contract deferred error checking, and state/log assertions.
/// Non-mocked subsystem accessors (`verifier`, `protocol`, `producer`, `config`) return `None`.
pub trait MockZenon: Zenon {
    /// Stops the mock node synchronously, panicking if shutdown returns an error.
    fn stop_panic(&self);

    /// Has the scheduled consensus pillar produce and cement one momentum.
    fn insert_new_momentum(&self);

    /// Produces and cements momentums sequentially until the frontier reaches `target_height`.
    fn insert_momentums_to(&self, target_height: u64);

    /// Submits a send block targeting an embedded contract and returns a late-resolving
    /// [`Expecter`] that reports the contract's returned error after two further calls of
    /// [`MockZenon::insert_new_momentum`]: one confirms the call, the next slot receives it.
    fn call_contract(&self, template: AccountBlock) -> Expecter;

    /// Generates and inserts a `UserSend` block, asserting `expected_error` and
    /// `expected_vm_changes` (`SKIP_VM_CHANGES` skips the patch-diff assertion).
    fn insert_send_block(
        &self,
        template: AccountBlock,
        expected_error: Option<&str>,
        expected_vm_changes: &str,
    ) -> Option<AccountBlock>;

    /// Generates a `UserSend` block and asserts that the account pool rejects it with an error
    /// matching `expected_error`.
    fn insert_send_block_rejected(&self, template: AccountBlock, expected_error: &str);

    /// Generates and inserts a `UserReceive` block for `from_header`, asserting
    /// `expected_error` and `expected_vm_changes`.
    fn insert_receive_block(
        &self,
        from_header: AccountHeader,
        template: Option<AccountBlock>,
        expected_error: Option<&str>,
        expected_vm_changes: &str,
    ) -> Option<AccountBlock>;

    /// Captures per-instance logfmt output for `target` (e.g. `zenon_common::logs::targets::EMBEDDED`).
    fn save_logs(&self, target: &'static str) -> Expecter;

    /// Asserts that `address` holds exactly `expected` of `standard` at the account frontier.
    fn expect_balance(&self, address: Address, standard: ZenonTokenStandard, expected: i64);

    /// Asserts that `address` has exactly `expected` fused QSR in the frontier chain cache.
    fn expect_cache_fused_amount(&self, address: Address, expected: i64);
}
