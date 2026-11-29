//! Error types and exact error messages matching Go `wallet/errors.go` and `wallet/crypto.go`.

use std::io;
use std::path::PathBuf;

/// Sentinel message prefix for [`WalletError::KeyFileNotDurable`], matching Go
/// `wallet.ErrKeyFileNotDurable`.
pub const ERR_KEY_FILE_NOT_DURABLE_MSG: &str =
    "key file written, but its directory could not be synced: the rename may not survive a crash";

/// Errors returned by wallet key derivation, keystore, keyfile, and manager operations.
#[derive(Debug, thiserror::Error)]
pub enum WalletError {
    // === KeyFile content errors ===
    /// Returned when a `KeyFile` declares a crypto version this build does not understand.
    #[error("unable to read KeyFile. Invalid version")]
    KeyFileInvalidVersion,

    /// Returned when a `KeyFile` names a cipher other than `aes-256-gcm`.
    #[error("unable to read KeyFile. Invalid cipherName")]
    KeyFileInvalidCipher,

    /// Returned when a `KeyFile` names a KDF other than `argon2.IDKey`.
    #[error("unable to read KeyFile. Invalid key derivation function (KDF)")]
    KeyFileInvalidKdf,

    /// Returned when a `KeyFile`'s GCM nonce is not 12 bytes.
    #[error("unable to read KeyFile. Invalid nonce length")]
    KeyFileInvalidNonce,

    /// Returned by `KeyFile::decrypt` when the cleartext `baseAddress` does not match the
    /// address derived from the decrypted seed.
    #[error("unable to open KeyFile. Its base address does not match its key")]
    KeyFileAddressMismatch,

    /// Returned by `KeyFile::write` when the file is already renamed into place at `path`
    /// but syncing its parent directory failed.
    #[error("{ERR_KEY_FILE_NOT_DURABLE_MSG}: {}: {source}", path.display())]
    KeyFileNotDurable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    // === KeyStore errors ===
    /// Returned by `KeyStore::find_address` when the address is not produced within the search bound.
    #[error("the provided address could not be derived from the key store")]
    AddressNotFound,

    /// Returned when a `KeyFile` cannot be decrypted with the supplied password.
    #[error("the key store could not be decrypted with the provided password")]
    WrongPassword,

    /// Returned by `KeyStore::encrypt` when the store holds no valid BIP-39 entropy.
    #[error("the key store holds no valid entropy to encrypt")]
    KeyStoreNoEntropy,

    // === Manager errors ===
    /// Returned when an operation needs an unlocked `KeyStore` but the store is still locked.
    #[error("the key store is locked")]
    KeyStoreLocked,

    /// Returned when no `KeyFile` for the requested path exists in the manager.
    #[error("the provided key store could not be found in the data directory")]
    KeyStoreNotFound,

    // === Derivation errors ===
    /// Returned when a derivation path is malformed or overflows `u32`.
    #[error("invalid derivation path")]
    InvalidPath,

    /// Returned when key derivation is attempted from an empty seed.
    #[error("empty derivation seed")]
    InvalidSeed,

    /// Returned for any attempt at non-hardened derivation, which Ed25519 does not support.
    #[error("no public derivation for ed25519")]
    NoPublicDerivation,

    // === Signature & crypto errors ===
    /// Returned by `verify_signature` when `pubkey.len() != 32`.
    #[error("ed25519: bad public key length; length={0}")]
    BadPublicKeyLength(usize),

    /// Returned when an invalid Ed25519 private key length is supplied.
    #[error("ed25519: bad private key length; length={0}")]
    BadPrivateKeyLength(usize),

    /// Returned on invalid BIP-39 entropy or mnemonic input.
    #[error("bip39 error: {0}")]
    Bip39(String),

    /// Returned when Argon2id key derivation fails.
    #[error("argon2 error: {0}")]
    Argon2(String),

    /// Returned when AES-256-GCM cipher initialization or sealing fails.
    #[error("cipher error: {0}")]
    Cipher(String),

    /// Filesystem I/O error.
    #[error(transparent)]
    Io(#[from] io::Error),

    /// JSON serialization or deserialization error.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
