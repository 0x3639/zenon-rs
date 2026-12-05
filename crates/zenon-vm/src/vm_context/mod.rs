//! Typestate execution contexts for account-block and momentum VM execution.
//!
//! Replaces v1's 4-`Option` `AccountVmContextImpl` and `Arc<dyn Db>` virtual calls with four
//! zero-cost concrete account context structs over [`zenon_store::FlatOverlay`] plus concrete
//! [`MomentumVmCtx`]:
//! - [`UserVmCtx`]: user send/receive execution (`FlatOverlay` + `CacheReader`, no momentum/pillar)
//! - [`EmbeddedVmCtx`]: embedded contract execution (`FlatOverlay` + `MomentumStore` + `CacheReader` + `PillarReader`)
//! - [`PlasmaVmCtx`]: read-only base-plasma & spork context (`CacheReader` / `SporkIndex`, no overlay)
//! - [`GenesisVmCtx`]: genesis block synthesis (`FlatOverlay`, no cache/momentum/pillar)
//! - [`MomentumVmCtx`]: momentum execution over `MomentumStore<FlatOverlay>`
//!
//! Zero `deal_with_err`, zero `Arc<dyn Db>`, zero mutable process globals.

pub mod account_context;
pub mod balance;
pub mod interfaces;
pub mod lifecycle;
pub mod momentum_context;
pub mod spork;
pub mod state;

pub use account_context::{
    new_genesis_account_context, new_genesis_account_context_with_params, BlockVmCtx,
    EmbeddedVmCtx, GenesisVmCtx, PlasmaVmCtx, UserVmCtx,
};
pub use interfaces::{AccountExecCtx, KvStateSnapshot, SporkQuery, SporkSource};
pub use momentum_context::{
    new_genesis_momentum_vm_context, new_genesis_momentum_vm_context_with_params, MomentumVmCtx,
};
