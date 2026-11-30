//! Execution contexts for account-block and momentum VM execution.
//!
//! 1:1 port of Go `vm/vm_context/` (`interfaces.go`, `account_context.go`,
//! `momentum_context.go`, `lifecycle.go`, `balance.go`, `spork.go`, `state.go`),
//! threading [`zenon_common::params::ProtocolParams`] through every context with zero mutable
//! process globals.

pub mod account_context;
pub mod balance;
pub mod interfaces;
pub mod lifecycle;
pub mod momentum_context;
pub mod spork;
pub mod state;

pub use account_context::{
    new_account_context, new_account_context_with_params, new_genesis_account_context,
    new_genesis_account_context_with_params, AccountVmContextImpl,
};
pub use interfaces::{AccountVmContext, MomentumVmContext};
pub use momentum_context::{
    new_genesis_momentum_vm_context, new_genesis_momentum_vm_context_with_params,
    new_momentum_vm_context, new_momentum_vm_context_with_params, MomentumVmContextImpl,
};
