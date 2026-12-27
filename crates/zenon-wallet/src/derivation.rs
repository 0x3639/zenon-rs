//! SLIP-0010 Ed25519 hardened hierarchical key derivation (`m/44'/73404'/index'`).
//!
//! Paths are read as in go-zenon-v1 `internal/crypto/slip0010.go`.

use hmac::{Hmac, Mac};
use sha2::Sha512;
use zenon_common::ascii::parse_zenon_bip44_account_path;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::errors::WalletError;
use crate::keypair::KeyPair;

/// BIP-44 derivation path format for Zenon accounts (coin type `73404`, hardened-only).
pub const ZENON_ACCOUNT_PATH_FORMAT: &str = "m/44'/73404'/%d'";

/// SLIP-0010 hardened child offset (`2^31 = 0x8000_0000`).
pub const FIRST_HARDENED_INDEX: u32 = 0x8000_0000;

const SEED_MODIFIER: &[u8] = b"ed25519 seed";

type HmacSha512 = Hmac<Sha512>;

#[derive(Zeroize, ZeroizeOnDrop)]
struct Slip10Key {
    key: [u8; 32],
    chain_code: [u8; 32],
}

impl Slip10Key {
    fn new_master(seed: &[u8]) -> Self {
        let mut mac =
            HmacSha512::new_from_slice(SEED_MODIFIER).expect("HMAC-SHA512 accepts any key length");
        mac.update(seed);
        let mut sum = mac.finalize().into_bytes();
        let mut key = [0u8; 32];
        let mut chain_code = [0u8; 32];
        key.copy_from_slice(&sum[..32]);
        chain_code.copy_from_slice(&sum[32..]);
        sum.zeroize();
        Self { key, chain_code }
    }

    /// The hardened child `index`, the only kind that Ed25519 has. `index` is below 2^31.
    fn derive(&self, index: u32) -> Self {
        let mut data = [0u8; 1 + 32 + 4];
        data[0] = 0x00;
        data[1..33].copy_from_slice(&self.key);
        data[33..37].copy_from_slice(&(index + FIRST_HARDENED_INDEX).to_be_bytes());

        let mut mac = HmacSha512::new_from_slice(&self.chain_code)
            .expect("HMAC-SHA512 accepts any key length");
        mac.update(&data);
        data.zeroize();

        let mut sum = mac.finalize().into_bytes();
        let mut key = [0u8; 32];
        let mut chain_code = [0u8; 32];
        key.copy_from_slice(&sum[..32]);
        chain_code.copy_from_slice(&sum[32..]);
        sum.zeroize();

        Self { key, chain_code }
    }

    fn to_key_pair(&self) -> KeyPair {
        KeyPair::from_seed(self.key)
    }
}

/// Formats the standard Zenon BIP-44 account derivation path `m/44'/73404'/{index}'`.
#[must_use]
pub fn format_account_path(index: u32) -> String {
    format!("m/44'/73404'/{index}'")
}

/// Parses a canonical Zenon BIP-44 account path (`m/44'/73404'/{index}'`), returning `index`.
#[must_use]
pub fn parse_account_path(path: &str) -> Option<u32> {
    parse_zenon_bip44_account_path(path)
}

/// Splits `path` into the indexes of its hardened segments (go-zenon-v1
/// `crypto.DeriveSLIP0010Path`): `m` alone is the master key, and `'`, `h` and `H` all mark a
/// hardened index.
fn parse_path(path: &str) -> Result<Vec<u32>, WalletError> {
    let mut segments = path.split('/');
    if segments.next() != Some("m") {
        return Err(WalletError::InvalidPath);
    }
    let index = |segment: &str| {
        if segment.is_empty() {
            return Err(WalletError::InvalidPath);
        }
        let digits = segment.strip_suffix(['\'', 'h', 'H']);
        let digits = digits.ok_or(WalletError::NoPublicDerivation)?;
        // `parse` would take a plus sign.
        let index = digits.parse().ok().filter(|_| !digits.starts_with('+'));
        index
            .filter(|&index| index < FIRST_HARDENED_INDEX)
            .ok_or(WalletError::InvalidPath)
    };
    segments.map(index).collect()
}

/// Reports whether [`derive_for_path`] derives a key for `path`.
#[must_use]
pub fn is_valid_path(path: &str) -> bool {
    parse_path(path).is_ok()
}

/// Derives the Ed25519 [`KeyPair`] at the hardened SLIP-0010 `path` from `seed`, which may be empty
/// (go-zenon-v1 `crypto.DeriveSLIP0010Path`).
pub fn derive_for_path(path: &str, seed: &[u8]) -> Result<KeyPair, WalletError> {
    let mut key = Slip10Key::new_master(seed);
    for index in parse_path(path)? {
        key = key.derive(index);
    }
    Ok(key.to_key_pair())
}

/// Derives the [`KeyPair`] for account `index` from `seed` along `m/44'/73404'/{index}'`
/// (go-zenon-v1 `crypto.DeriveZenonKey`).
pub fn derive_with_index(index: u32, seed: &[u8]) -> Result<KeyPair, WalletError> {
    if index >= FIRST_HARDENED_INDEX {
        return Err(WalletError::IndexRange);
    }
    derive_for_path(&format_account_path(index), seed)
}
