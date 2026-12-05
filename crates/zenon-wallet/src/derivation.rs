//! SLIP-0010 Ed25519 hardened hierarchical key derivation (`m/44'/73404'/index'`).
//!
//! 1:1 port of Go `wallet/derivation.go` using zero-regex pure-ASCII validation from
//! `zenon_common::ascii`.

use hmac::{Hmac, Mac};
use sha2::Sha512;
use zenon_common::ascii::{is_valid_derivation_path, parse_zenon_bip44_account_path};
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

    fn derive(&self, i: u32) -> Result<Self, WalletError> {
        // Ed25519 supports hardened derivation only.
        if i < FIRST_HARDENED_INDEX {
            return Err(WalletError::NoPublicDerivation);
        }

        let mut data = [0u8; 1 + 32 + 4];
        data[0] = 0x00;
        data[1..33].copy_from_slice(&self.key);
        data[33..37].copy_from_slice(&i.to_be_bytes());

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

        Ok(Self { key, chain_code })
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

/// Reports whether `path` is a valid hardened SLIP-0010 derivation path whose numeric
/// segments each fit in `u32` (matching Go `isValidPath`).
#[must_use]
pub fn is_valid_path(path: &str) -> bool {
    if !is_valid_derivation_path(path) {
        return false;
    }
    // Check each segment for u32 overflow, matching Go `strconv.ParseUint(..., 10, 32)`.
    path.split('/')
        .skip(1)
        .all(|seg| seg.trim_end_matches('\'').parse::<u32>().is_ok())
}

/// Derives an Ed25519 [`KeyPair`] for a hardened BIP-44 / SLIP-0010 `path` and `seed`.
///
/// Matches Go `wallet.DeriveForPath`:
/// - Validates `path` first (`WalletError::InvalidPath`)
/// - Rejects empty `seed` (`WalletError::InvalidSeed`)
/// - Adds `FIRST_HARDENED_INDEX` with wrapping `u32` arithmetic (matching Go
///   `uint32(i64) + FirstHardenedIndex`), returning `WalletError::NoPublicDerivation` if the
///   wrapped child index falls below `FIRST_HARDENED_INDEX`.
pub fn derive_for_path(path: &str, seed: &[u8]) -> Result<KeyPair, WalletError> {
    if !is_valid_path(path) {
        return Err(WalletError::InvalidPath);
    }
    if seed.is_empty() {
        return Err(WalletError::InvalidSeed);
    }

    let mut key = Slip10Key::new_master(seed);
    for segment in path.split('/').skip(1) {
        let idx = segment
            .trim_end_matches('\'')
            .parse::<u32>()
            .map_err(|_| WalletError::InvalidPath)?;
        key = key.derive(idx.wrapping_add(FIRST_HARDENED_INDEX))?;
    }

    Ok(key.to_key_pair())
}

/// Derives the [`KeyPair`] for account `index` from `seed` along `m/44'/73404'/{index}'`.
///
/// Mirrors Go `wallet.DeriveWithIndex`.
pub fn derive_with_index(index: u32, seed: &[u8]) -> Result<KeyPair, WalletError> {
    derive_for_path(&format_account_path(index), seed)
}
