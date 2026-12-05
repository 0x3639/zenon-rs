//! JSON-RPC 2.0 server, subscriptions, ledger/stats APIs, and 12 embedded contract RPC namespaces.
//!
//! 1:1 port of Go `rpc/`.

pub mod api;
pub mod apis;
pub mod server;
pub mod transport;

#[cfg(test)]
mod api_tests;

pub use api::embedded;
pub use api::subscribe;
pub use apis::{get_apis, get_public_apis};
pub use server::{Api, Client, Notifier, Server, Subscription, SubscriptionId};
