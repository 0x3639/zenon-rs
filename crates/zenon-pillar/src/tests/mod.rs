//! Ported Go `pillar/*_test.go` suites plus Rust lifecycle/parity tests.

mod content_selector_acknowledgement_test;
mod content_selector_byte_budget_test;
mod content_selector_legacy_test;
mod content_selector_prealloc_test;
mod content_selector_proto_budget_test;
mod content_selector_test;
mod manager_gate_test;
mod rlp_size_validation_test;
pub(crate) mod stubs;
mod worker_updater_test;
