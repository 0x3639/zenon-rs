//! AES-256-GCM keyfile encryption/decryption, OS CSPRNG entropy, and Ed25519 verification.
//!
//! 1:1 port of Go `wallet/crypto.go`.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use rand::rngs::OsRng;
use rand::RngCore;
use zenon_common::crypto::ed25519_verify;

use crate::errors::WalletError;

/// Additional authenticated data bound into every `KeyFile` AES-256-GCM tag (`gcmAdditionData`).
pub const GCM_ADDITION_DATA: &[u8] = b"zenon";

/// Standard 96-bit AES-GCM nonce length (`gcmNonceSize = 12`).
pub const GCM_NONCE_SIZE: usize = 12;

/// Byte length of an Ed25519 public key (`ed25519.PublicKeySize`).
pub const ED25519_PUBLIC_KEY_SIZE: usize = 32;

/// Byte length of an Ed25519 private key (`seed[32] || pubkey[32]`, matching Go `ed25519.PrivateKeySize`).
pub const ED25519_PRIVATE_KEY_SIZE: usize = 64;

/// Byte length of an Ed25519 private seed (`ed25519.SeedSize`).
pub const ED25519_SEED_SIZE: usize = 32;

/// Byte length of an Ed25519 signature (`ed25519.SignatureSize`).
pub const ED25519_SIGNATURE_SIZE: usize = 64;

/// Seals `in_text` under `key` with AES-256-GCM, a fresh 12-byte OS CSPRNG nonce, and AAD `"zenon"`.
pub(crate) fn aes_gcm_encrypt(
    key: &[u8],
    in_text: &[u8],
) -> Result<(Vec<u8>, Vec<u8>), WalletError> {
    let nonce = get_entropy_csprng(GCM_NONCE_SIZE);
    let out_text = aes_gcm_encrypt_with_nonce(key, in_text, &nonce)?;
    Ok((out_text, nonce))
}

/// Seals `in_text` under `key` and explicit `nonce` with AES-256-GCM and AAD `"zenon"`.
pub(crate) fn aes_gcm_encrypt_with_nonce(
    key: &[u8],
    in_text: &[u8],
    nonce: &[u8],
) -> Result<Vec<u8>, WalletError> {
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| WalletError::Cipher(format!("invalid AES-256 key: {e}")))?;
    let nonce_arr: [u8; GCM_NONCE_SIZE] = nonce
        .try_into()
        .map_err(|_| WalletError::KeyFileInvalidNonce)?;
    let gcm_nonce = Nonce::from(nonce_arr);
    cipher
        .encrypt(
            &gcm_nonce,
            Payload {
                msg: in_text,
                aad: GCM_ADDITION_DATA,
            },
        )
        .map_err(|e| WalletError::Cipher(format!("AES-GCM seal failed: {e}")))
}

/// Opens an AES-256-GCM `cipher_text` under `key` and `nonce` with AAD `"zenon"`.
///
/// Validates `nonce.len() == GCM_NONCE_SIZE` before invoking AEAD decryption so malformed
/// key files never panic, returning [`WalletError::KeyFileInvalidNonce`].
pub(crate) fn aes_gcm_decrypt(
    key: &[u8],
    cipher_text: &[u8],
    nonce: &[u8],
) -> Result<Vec<u8>, WalletError> {
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| WalletError::Cipher(format!("invalid AES-256 key: {e}")))?;
    let nonce_arr: [u8; GCM_NONCE_SIZE] = nonce
        .try_into()
        .map_err(|_| WalletError::KeyFileInvalidNonce)?;
    let gcm_nonce = Nonce::from(nonce_arr);
    cipher
        .decrypt(
            &gcm_nonce,
            Payload {
                msg: cipher_text,
                aad: GCM_ADDITION_DATA,
            },
        )
        .map_err(|e| WalletError::Cipher(format!("AES-GCM open failed: {e}")))
}

/// Returns `n` cryptographically secure random bytes from the operating system CSPRNG.
///
/// Mirrors Go `wallet.GetEntropyCSPRNG(n)`: panics if the OS random source fails, since
/// proceeding with weak randomness would be unsafe.
pub fn get_entropy_csprng(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    if let Err(err) = OsRng.try_fill_bytes(&mut buf) {
        panic!("reading from OS CSPRNG failed: {err}");
    }
    buf
}

/// Reports whether `sig` is a valid Ed25519 signature of `message` under `pubkey`.
///
/// Matches Go `wallet.VerifySignature`: returns [`WalletError::BadPublicKeyLength`] if
/// `pubkey.len() != 32`, and otherwise returns `Ok(ed25519_verify(pubkey, message, sig))`.
pub fn verify_signature(pubkey: &[u8], message: &[u8], sig: &[u8]) -> Result<bool, WalletError> {
    if pubkey.len() != ED25519_PUBLIC_KEY_SIZE {
        return Err(WalletError::BadPublicKeyLength(pubkey.len()));
    }
    Ok(ed25519_verify(pubkey, message, sig))
}
