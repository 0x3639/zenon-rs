//! Ed25519 account `KeyPair` with secret-key zeroization on `Drop`.
//!
//! 1:1 port of Go `wallet/keypair.go`.

use std::fmt;

use zenon_common::crypto::{ed25519_public_key, ed25519_sign, ed25519_verify};
use zenon_common::encoding::hex::encode_hex;
use zenon_common::types::{pub_key_to_address, Address, ZERO_ADDRESS};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::crypto::{
    ED25519_PRIVATE_KEY_SIZE, ED25519_PUBLIC_KEY_SIZE, ED25519_SEED_SIZE, ED25519_SIGNATURE_SIZE,
};
use crate::errors::WalletError;

/// A single derived account: an Ed25519 key pair together with the Zenon [`Address`]
/// derived from its public key.
///
/// `private` uses Go's 64-byte `ed25519.PrivateKey` layout (`seed[0..32] || public[0..32]`)
/// and is zeroized in place when the `KeyPair` is dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyPair {
    /// 32-byte Ed25519 public key.
    pub public: [u8; ED25519_PUBLIC_KEY_SIZE],
    /// 64-byte Ed25519 private key (`seed[32] || public[32]`), zeroized on `Drop`.
    pub private: [u8; ED25519_PRIVATE_KEY_SIZE],
    /// Zenon user address derived from `public` (`[0x00] || SHA3_256(public)[0..19]`).
    pub address: Address,
}

impl KeyPair {
    /// Constructs a [`KeyPair`] from a 32-byte Ed25519 seed, deriving the public key,
    /// 64-byte Go-compatible private key (`seed || pubkey`), and Zenon [`Address`].
    pub fn from_seed(mut seed: [u8; ED25519_SEED_SIZE]) -> Self {
        let public = ed25519_public_key(&seed);
        let mut private = [0u8; ED25519_PRIVATE_KEY_SIZE];
        private[..ED25519_SEED_SIZE].copy_from_slice(&seed);
        private[ED25519_SEED_SIZE..].copy_from_slice(&public);
        let address = pub_key_to_address(&public);
        seed.zeroize();
        Self {
            public,
            private,
            address,
        }
    }

    /// Constructs a [`KeyPair`] from a 64-byte Go-layout Ed25519 private key (`seed || pubkey`).
    pub fn from_private_bytes(private_bytes: &[u8]) -> Result<Self, WalletError> {
        if private_bytes.len() != ED25519_PRIVATE_KEY_SIZE {
            return Err(WalletError::BadPrivateKeyLength(private_bytes.len()));
        }
        let mut seed = [0u8; ED25519_SEED_SIZE];
        seed.copy_from_slice(&private_bytes[..ED25519_SEED_SIZE]);
        Ok(Self::from_seed(seed))
    }

    /// Constructs a placeholder [`KeyPair`] carrying only `address` (with zeroed keys),
    /// matching test helpers such as Go `&wallet.KeyPair{Address: producer}`.
    pub const fn from_address_only(address: Address) -> Self {
        Self {
            public: [0u8; ED25519_PUBLIC_KEY_SIZE],
            private: [0u8; ED25519_PRIVATE_KEY_SIZE],
            address,
        }
    }

    /// Returns the 32-byte Ed25519 seed prefix (`kp.Private.Seed()` in Go).
    pub fn seed(&self) -> &[u8; ED25519_SEED_SIZE] {
        self.private[..ED25519_SEED_SIZE]
            .try_into()
            .expect("private key is always 64 bytes")
    }

    /// Returns the 32-byte Ed25519 public key.
    #[inline]
    pub const fn public_bytes(&self) -> &[u8; ED25519_PUBLIC_KEY_SIZE] {
        &self.public
    }

    /// Returns the 64-byte Ed25519 private key (`seed || pubkey`).
    #[inline]
    pub const fn private_bytes(&self) -> &[u8; ED25519_PRIVATE_KEY_SIZE] {
        &self.private
    }

    /// Returns the derived Zenon [`Address`].
    #[inline]
    pub const fn address(&self) -> Address {
        self.address
    }

    /// Returns the 64-byte RFC 8032 Ed25519 signature of `message` under this key pair.
    pub fn sign(&self, message: &[u8]) -> [u8; ED25519_SIGNATURE_SIZE] {
        let mut seed = [0u8; ED25519_SEED_SIZE];
        seed.copy_from_slice(&self.private[..ED25519_SEED_SIZE]);
        let sig = ed25519_sign(&seed, message);
        seed.zeroize();
        sig
    }

    /// Reports whether `signature` is a valid Ed25519 signature of `message` under `self.public`.
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        ed25519_verify(&self.public, message, signature)
    }

    /// Signs `data` and returns `(signature, address, public_key)`, mirroring Go `KeyPair.Signer`.
    pub fn signer(&self, data: &[u8]) -> Result<(Vec<u8>, Address, Vec<u8>), WalletError> {
        Ok((self.sign(data).to_vec(), self.address, self.public.to_vec()))
    }
}

impl Default for KeyPair {
    fn default() -> Self {
        Self::from_address_only(ZERO_ADDRESS)
    }
}

impl Zeroize for KeyPair {
    fn zeroize(&mut self) {
        self.private.zeroize();
        self.public.zeroize();
        self.address = ZERO_ADDRESS;
    }
}

impl Drop for KeyPair {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl ZeroizeOnDrop for KeyPair {}

impl fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyPair")
            .field("address", &self.address)
            .field("public", &encode_hex(&self.public))
            .field("private", &"[REDACTED]")
            .finish()
    }
}
