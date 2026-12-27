//! Test-only fault injection helper for [`crate::zenon::mock::MockZenonImpl`]
//! (`zenon/mock/fault_injection.go`).

use zenon_common::types::Address;

use crate::zenon::mock::zenon::MockZenonImpl;

impl MockZenonImpl {
    /// Makes the mock reject every account block for `address` instead of inserting it,
    /// until called again with `None` (`mockZenon.HoldInsertsFor`).
    ///
    /// Call between momentum rounds, never while one is running.
    pub fn hold_inserts_for(&self, address: Option<Address>) {
        *self.fail_insert_for.lock() = address;
    }

    /// Makes a peer's copy of the next account block generated for `address` reach the pool just
    /// before the block itself.
    pub fn peer_inserts_first(&self, address: Address) {
        *self.peer_inserts_first_for.lock() = Some(address);
    }
}
