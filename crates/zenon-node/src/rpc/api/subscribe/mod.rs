//! Ledger JSON-RPC publish/subscribe server and API (`rpc/api/subscribe/`).

pub mod api;

#[cfg(test)]
mod tests;

pub use api::{
    account_block_events, AccountBlock, Momentum, Stream, SubscribeApi, SubscribeServer,
    DEFAULT_MAX_SUBSCRIPTIONS, ERR_SUBSCRIPTION_LIMIT_REACHED,
};
