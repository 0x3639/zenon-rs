//! HD BIP-39 / SLIP-0010 Ed25519 wallet, Argon2id/AES-256-GCM `KeyFile`, and `Manager`.
//!
//! 1:1 behavioral port of Go `wallet/` (`crypto.go`, `derivation.go`, `errors.go`, `keyfile.go`,
//! `keypair.go`, `keystore.go`, `manager.go`, `password.go`).

#![forbid(unsafe_code)]

pub mod bip39;
pub mod crypto;
pub mod derivation;
pub mod errors;
pub mod keyfile;
pub mod keypair;
pub mod keystore;
pub mod manager;
pub mod password;
#[cfg(test)]
mod tests;

pub use bip39::{Entropy, Mnemonic, Seed};
pub use crypto::{
    get_entropy_csprng, verify_signature, ED25519_PRIVATE_KEY_SIZE, ED25519_PUBLIC_KEY_SIZE,
    ED25519_SEED_SIZE, ED25519_SIGNATURE_SIZE, GCM_ADDITION_DATA, GCM_NONCE_SIZE,
};
pub use derivation::{
    derive_for_path, derive_with_index, format_account_path, is_valid_path, parse_account_path,
    FIRST_HARDENED_INDEX, ZENON_ACCOUNT_PATH_FORMAT,
};
pub use errors::{WalletError, ERR_KEY_FILE_NOT_DURABLE_MSG};
pub use keyfile::{
    parse_key_file, read_key_file, Argon2Params, CryptoParams, KeyFile, AES_MODE, ARGON_NAME,
    CRYPTO_STORE_VERSION,
};
pub use keypair::KeyPair;
pub use keystore::{
    entropy_from_mnemonic, is_mnemonic_valid, new_entropy, new_mnemonic, seed_from_mnemonic,
    KeyStore, MAX_SEARCH_INDEX,
};
pub use manager::{Config, Manager, DEFAULT_MAX_INDEX};
pub use password::{
    derive_argon2id_key, ARGON2_KEY_LEN, ARGON2_MEMORY_KIB, ARGON2_SALT_LEN, ARGON2_THREADS,
    ARGON2_TIME,
};
