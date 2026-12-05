//! Pillar momentum producer: manager, worker, content selection, contract auto-receive, and
//! embedded-contract updates.
//!
//! 1:1 port of Go `pillar/`.

#![forbid(unsafe_code)]

pub mod content_selector;
pub mod errors;
pub mod interfaces;
pub mod manager;
mod worker;
mod worker_contract_generator;
mod worker_momentum;
mod worker_updater;

#[cfg(test)]
mod tests;

pub use content_selector::{
    new_momentum_content_selector, new_momentum_content_selector_with_acknowledgement,
    ContentSelector, MomentumContentSelector,
};
pub use errors::PillarError;
pub use interfaces::{BoxFuture, Manager};
pub use manager::{
    new_pillar, new_pillar_with_params, new_pillar_with_supervisor, PillarManager,
    PRODUCER_EVENT_QUEUE,
};
pub use worker_contract_generator::{ExecutionReceipt, ReceiptListener};
