//! Embedded contract method implementations (`vm/embedded/implementation/`).
//!
//! - [`common`]: Shared update throttle, epoch ratchet, reward bookkeeping (`CollectReward`),
//!   QSR deposit/withdraw, donations, pillar voting, time challenges, and guardian validation.
//! - [`group_a`] & [`group_b`]: Partitioned contract suites combined by [`crate::embedded`].

pub mod common;
pub mod group_a;
pub mod group_b;

#[cfg(test)]
mod hardening_vector_tests;
