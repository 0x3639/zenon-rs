//! Embedded Alphanet genesis JSON and lazy parsed [`GenesisConfig`].
//!
//! 1:1 port of Go `chain/genesis/embedded_genesis.go` and `embedded_genesis_string.go`.

use std::sync::LazyLock;

use crate::config::{decode_genesis_config_json, GenesisConfig};

/// Verbatim Alphanet embedded genesis JSON (byte-exact copy of Go `embeddedGenesisStr`).
pub const EMBEDDED_GENESIS_JSON: &str = include_str!("embedded_genesis.json");

/// Parsed immutable Alphanet [`GenesisConfig`], decoded once on first access.
pub static EMBEDDED_GENESIS: LazyLock<GenesisConfig> = LazyLock::new(|| {
    decode_genesis_config_json(EMBEDDED_GENESIS_JSON.as_bytes())
        .expect("embedded Alphanet genesis JSON must parse cleanly")
});

/// Returns a reference to the embedded Alphanet [`GenesisConfig`], or `None` if empty.
pub fn embedded_genesis_opt() -> Option<&'static GenesisConfig> {
    if EMBEDDED_GENESIS_JSON.is_empty() {
        None
    } else {
        Some(&EMBEDDED_GENESIS)
    }
}

/// Returns a reference to the embedded Alphanet [`GenesisConfig`].
#[inline]
pub fn embedded_genesis() -> &'static GenesisConfig {
    &EMBEDDED_GENESIS
}
