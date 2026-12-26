//! Error types and exact error messages matching Go `wallet/errors.go` and `wallet/crypto.go`.

use std::fmt;
use std::io;
use std::path::PathBuf;

/// Sentinel message prefix for [`WalletError::KeyFileNotDurable`], matching Go
/// `wallet.ErrKeyFileNotDurable`.
pub const ERR_KEY_FILE_NOT_DURABLE_MSG: &str =
    "key file written, but its directory could not be synced: the rename may not survive a crash";

/// Errors returned by wallet key derivation, keystore, keyfile, and manager operations.
///
/// The `wallet: …` texts are those of go-zenon-v1 `internal/wallet`.
#[derive(Debug)]
pub enum WalletError {
    /// The keyfile has a format version other than 1.
    KeyFileInvalidVersion,
    /// The keyfile names a cipher other than `aes-256-gcm`.
    KeyFileInvalidCipher,
    /// The keyfile names a KDF other than `argon2.IDKey`.
    KeyFileInvalidKdf,
    /// The AES-GCM nonce is not 12 bytes.
    KeyFileInvalidNonce,
    /// The Argon2id salt is not 16 bytes.
    KeyFileInvalidSalt,
    /// The ciphertext is shorter than the authentication tag.
    KeyFileInvalidCipherData,
    /// The address in the keyfile is not the one of the key it holds.
    KeyFileAddressMismatch,
    /// Returned by `KeyFile::write` when the file is already renamed into place at `path`
    /// but syncing its parent directory failed.
    KeyFileNotDurable { path: PathBuf, source: io::Error },
    /// Returned by `KeyStore::find_address` when the address is not produced within the search bound.
    AddressNotFound,
    /// The keyfile does not decrypt: wrong password or damaged data.
    WrongPassword,
    /// The entropy is not 16, 20, 24, 28 or 32 bytes.
    InvalidEntropyLength,
    /// The `KeyStore` was scrubbed or never filled.
    KeyStoreLocked,
    /// Returned when a keyfile is read from or written to an empty path.
    EmptyKeyFilePath,
    /// Returned by `Manager::open` after `Manager::stop`.
    ManagerStopped,
    /// Returned when a derivation path is malformed or overflows `u32`.
    InvalidPath,
    /// Returned when key derivation is attempted from an empty seed.
    InvalidSeed,
    /// Returned for an account index that has no hardened child (2^31 and above).
    IndexRange,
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
            Self::KeyFileInvalidVersion => f.write_str("wallet: unsupported keyfile version"),
            Self::KeyFileInvalidCipher => f.write_str("wallet: unsupported keyfile cipher"),
            Self::KeyFileInvalidKdf => f.write_str("wallet: unsupported keyfile KDF"),
            Self::KeyFileInvalidNonce => {
                f.write_str("wallet: invalid AES-GCM nonce length (must be 12 bytes)")
            }
            Self::KeyFileInvalidSalt => {
                f.write_str("wallet: invalid Argon2id salt length (must be 16 bytes)")
            }
            Self::KeyFileInvalidCipherData => f.write_str("wallet: invalid keyfile cipherData"),
            Self::KeyFileAddressMismatch => {
                f.write_str("wallet: decrypted baseAddress does not match keyfile baseAddress")
            }
            Self::KeyFileNotDurable { path, source } => {
                write!(
                    f,
                    "{ERR_KEY_FILE_NOT_DURABLE_MSG}: {}: {source}",
                    path.display()
                )
            }
            Self::AddressNotFound => {
                f.write_str("wallet: address not found within search index limit")
            }
            Self::WrongPassword => f.write_str("wallet: keyfile decryption failed"),
            Self::InvalidEntropyLength => {
                f.write_str("wallet: entropy must be 16, 20, 24, 28, or 32 bytes")
            }
            Self::KeyStoreLocked => f.write_str("wallet: keystore is zeroized or uninitialized"),
            Self::EmptyKeyFilePath => f.write_str("wallet: empty keyfile path"),
            Self::ManagerStopped => f.write_str("wallet: manager is stopped"),
            Self::InvalidPath => f.write_str("invalid derivation path"),
            Self::InvalidSeed => f.write_str("empty derivation seed"),
            Self::IndexRange => f.write_str("crypto: SLIP-0010 child index exceeds 2^31 - 1"),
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
