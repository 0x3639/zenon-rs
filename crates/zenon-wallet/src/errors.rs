//! Error types and exact error messages matching Go `wallet/errors.go` and `wallet/crypto.go`.

use std::fmt;
use std::io;
use std::path::PathBuf;

/// Sentinel message prefix for [`WalletError::KeyFileNotDurable`], matching Go
/// `wallet.ErrKeyFileNotDurable`.
pub const ERR_KEY_FILE_NOT_DURABLE_MSG: &str =
    "key file written, but its directory could not be synced: the rename may not survive a crash";

/// Errors returned by wallet key derivation, keystore, keyfile, and manager operations.
#[derive(Debug)]
pub enum WalletError {
    /// Returned when a `KeyFile` declares a crypto version this build does not understand.
    KeyFileInvalidVersion,
    /// Returned when a `KeyFile` names a cipher other than `aes-256-gcm`.
    KeyFileInvalidCipher,
    /// Returned when a `KeyFile` names a KDF other than `argon2.IDKey`.
    KeyFileInvalidKdf,
    /// Returned when a `KeyFile`'s GCM nonce is not 12 bytes.
    KeyFileInvalidNonce,
    /// Returned by `KeyFile::decrypt` when the cleartext `baseAddress` does not match the
    /// address derived from the decrypted seed.
    KeyFileAddressMismatch,
    /// Returned by `KeyFile::write` when the file is already renamed into place at `path`
    /// but syncing its parent directory failed.
    KeyFileNotDurable { path: PathBuf, source: io::Error },
    /// Returned by `KeyStore::find_address` when the address is not produced within the search bound.
    AddressNotFound,
    /// Returned when a `KeyFile` cannot be decrypted with the supplied password.
    WrongPassword,
    /// Returned by `KeyStore::encrypt` when the store holds no valid BIP-39 entropy.
    KeyStoreNoEntropy,
    /// Returned when an operation needs an unlocked `KeyStore` but the store is still locked.
    KeyStoreLocked,
    /// Returned when a keyfile is read from or written to an empty path.
    EmptyKeyFilePath,
    /// Returned by `Manager::open` after `Manager::stop`.
    ManagerStopped,
    /// Returned when a derivation path is malformed or overflows `u32`.
    InvalidPath,
    /// Returned when key derivation is attempted from an empty seed.
    InvalidSeed,
    /// Returned for any attempt at non-hardened derivation, which Ed25519 does not support.
    NoPublicDerivation,
    /// Returned by `verify_signature` when `pubkey.len() != 32`.
    BadPublicKeyLength(usize),
    /// Returned when an invalid Ed25519 private key length is supplied.
    BadPrivateKeyLength(usize),
    /// Returned on invalid BIP-39 entropy or mnemonic input.
    Bip39(String),
    /// Returned when Argon2id key derivation fails.
    Argon2(String),
    /// Returned when AES-256-GCM cipher initialization or sealing fails.
    Cipher(String),
    /// Filesystem I/O error.
    Io(io::Error),
    /// JSON serialization or deserialization error.
    Json(serde_json::Error),
}

impl fmt::Display for WalletError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyFileInvalidVersion => f.write_str("unable to read KeyFile. Invalid version"),
            Self::KeyFileInvalidCipher => f.write_str("unable to read KeyFile. Invalid cipherName"),
            Self::KeyFileInvalidKdf => {
                f.write_str("unable to read KeyFile. Invalid key derivation function (KDF)")
            }
            Self::KeyFileInvalidNonce => {
                f.write_str("unable to read KeyFile. Invalid nonce length")
            }
            Self::KeyFileAddressMismatch => {
                f.write_str("unable to open KeyFile. Its base address does not match its key")
            }
            Self::KeyFileNotDurable { path, source } => {
                write!(
                    f,
                    "{ERR_KEY_FILE_NOT_DURABLE_MSG}: {}: {source}",
                    path.display()
                )
            }
            Self::AddressNotFound => {
                f.write_str("the provided address could not be derived from the key store")
            }
            Self::WrongPassword => {
                f.write_str("the key store could not be decrypted with the provided password")
            }
            Self::KeyStoreNoEntropy => {
                f.write_str("the key store holds no valid entropy to encrypt")
            }
            Self::KeyStoreLocked => f.write_str("the key store is locked"),
            Self::EmptyKeyFilePath => f.write_str("wallet: empty keyfile path"),
            Self::ManagerStopped => f.write_str("wallet: manager is stopped"),
            Self::InvalidPath => f.write_str("invalid derivation path"),
            Self::InvalidSeed => f.write_str("empty derivation seed"),
            Self::NoPublicDerivation => f.write_str("no public derivation for ed25519"),
            Self::BadPublicKeyLength(n) => write!(f, "ed25519: bad public key length; length={n}"),
            Self::BadPrivateKeyLength(n) => {
                write!(f, "ed25519: bad private key length; length={n}")
            }
            Self::Bip39(msg) => write!(f, "bip39 error: {msg}"),
            Self::Argon2(msg) => write!(f, "argon2 error: {msg}"),
            Self::Cipher(msg) => write!(f, "cipher error: {msg}"),
            Self::Io(err) => err.fmt(f),
            Self::Json(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for WalletError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::KeyFileNotDurable { source, .. } => Some(source),
            Self::Io(err) => Some(err),
            Self::Json(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for WalletError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<serde_json::Error> for WalletError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err)
    }
}
