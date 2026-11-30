//! Self-contained mock Zenon node test harness (`zenon/mock/`).

pub mod fault_injection;
pub mod interfaces;
pub mod zenon;

pub use interfaces::MockZenon;
pub use zenon::{
    new_mock_zenon, new_mock_zenon_with_custom_epoch_duration, new_mock_zenon_with_genesis,
    new_mock_zenon_with_params, ChainFrontierClock, MockZenonImpl, NO_VM_CHANGES, SKIP_VM_CHANGES,
};
