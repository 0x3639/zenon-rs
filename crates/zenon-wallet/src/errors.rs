//! Error types and exact error messages of go-zenon-v1 `internal/wallet` and `internal/crypto`.

use std::fmt;
use std::io;

/// Errors returned by wallet key derivation, keystore, keyfile, and manager operations.
///
/// The `wallet: …` and `crypto: …` texts are those of go-zenon-v1 `internal/wallet` and
/// `internal/crypto`.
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
    /// The derivation path is malformed, or has an index of 2^31 or above.
    InvalidPath,
    /// Returned for an account index that has no hardened child (2^31 and above).
    IndexRange,
    /// Returned for any attempt at non-hardened derivation, which Ed25519 does not support.
    NoPublicDerivation,
    /// The Ed25519 private key is not 64 bytes.
    InvalidPrivateKeyLength,
    /// No mnemonic encodes entropy of this length.
    InvalidBip39Entropy,
    /// The mnemonic has not 12, 15, 18, 21 or 24 words.
    InvalidBip39WordCount,
    /// The mnemonic has a word that is not in the English list.
    UnknownBip39Word,
    /// The checksum in the last word of the mnemonic is wrong.
    InvalidBip39Checksum,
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
            Self::InvalidPath => f.write_str("crypto: invalid SLIP-0010 derivation path"),
            Self::IndexRange => f.write_str("crypto: SLIP-0010 child index exceeds 2^31 - 1"),
            Self::NoPublicDerivation => {
                f.write_str("crypto: SLIP-0010 ed25519 requires hardened derivation index")
            }
            Self::InvalidPrivateKeyLength => {
                f.write_str("crypto: invalid ed25519 private key length")
            }
            Self::InvalidBip39Entropy => f.write_str("crypto: invalid BIP-39 entropy length"),
            Self::InvalidBip39WordCount => {
                f.write_str("crypto: invalid BIP-39 mnemonic word count")
            }
            Self::UnknownBip39Word => f.write_str("crypto: unknown BIP-39 English word"),
            Self::InvalidBip39Checksum => f.write_str("crypto: invalid BIP-39 mnemonic checksum"),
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
