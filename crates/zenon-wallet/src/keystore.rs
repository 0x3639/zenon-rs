//! In-memory decrypted BIP-39 [`KeyStore`] and BIP-39 entropy/mnemonic/seed helpers.
//!
//! 1:1 port of Go `wallet/keystore.go` backed by hand-rolled `crate::bip39` and `Zeroize` +
//! `ZeroizeOnDrop` secret scrubbing.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use zenon_common::types::{Address, ZERO_ADDRESS};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::bip39::{
    canonical_mnemonic_to_seed, entropy_to_mnemonic, is_valid_entropy_len, is_valid_mnemonic,
    mnemonic_to_entropy, mnemonic_to_seed,
};
use crate::crypto::{aes_gcm_encrypt_with_nonce, get_entropy_csprng, GCM_NONCE_SIZE};
use crate::derivation::{derive_for_path, derive_with_index, format_account_path};
use crate::errors::WalletError;
use crate::keyfile::{
    Argon2Params, CryptoParams, KeyFile, AES_MODE, ARGON_NAME, CRYPTO_STORE_VERSION,
};
use crate::keypair::KeyPair;
use crate::password::{PasswordHash, ARGON2_SALT_LEN};

/// Fixed upper bound for [`KeyStore::find_address`], matching Go `maxSearchIndex = 128`.
pub const MAX_SEARCH_INDEX: u32 = 128;

/// Generates `bit_size` bits of cryptographically secure BIP-39 entropy.
///
/// Valid bit sizes are 128, 160, 192, 224, and 256 (matching `go-bip39.NewEntropy`).
pub fn new_entropy(bit_size: usize) -> Result<Vec<u8>, WalletError> {
    if !(128..=256).contains(&bit_size) || !bit_size.is_multiple_of(32) {
        return Err(WalletError::InvalidBip39Entropy);
    }
    Ok(get_entropy_csprng(bit_size / 8))
}

/// Encodes raw BIP-39 entropy bytes (16, 20, 24, 28, or 32 bytes) into an English mnemonic phrase.
pub fn new_mnemonic(entropy: &[u8]) -> Result<String, WalletError> {
    Ok(entropy_to_mnemonic(entropy)?.into_string())
}

/// Decodes and validates an English BIP-39 mnemonic phrase back into its raw entropy bytes.
pub fn entropy_from_mnemonic(mnemonic: &str) -> Result<Vec<u8>, WalletError> {
    Ok(mnemonic_to_entropy(mnemonic)?.into_vec())
}

/// Derives the 64-byte BIP-39 seed from an English mnemonic phrase and passphrase.
pub fn seed_from_mnemonic(mnemonic: &str, passphrase: &str) -> Result<Vec<u8>, WalletError> {
    Ok(mnemonic_to_seed(mnemonic, passphrase)?.to_vec())
}

/// Reports whether `mnemonic` is a valid English BIP-39 mnemonic (word list + checksum).
#[must_use]
pub fn is_mnemonic_valid(mnemonic: &str) -> bool {
    is_valid_mnemonic(mnemonic)
}

/// Decrypted, in-memory form of a Zenon HD wallet: BIP-39 entropy, mnemonic, derived seed,
/// and base address (account index 0).
///
/// All secret buffers (`entropy`, `seed`, `mnemonic`) are zeroized both when [`KeyStore::zero`]
/// is called and automatically on `Drop`.
#[derive(Clone, Default)]
pub struct KeyStore {
    /// Raw BIP-39 entropy bytes (16..=32 bytes, multiple of 4).
    pub entropy: Vec<u8>,
    /// 64-byte BIP-39 seed derived with empty passphrase `""`.
    pub seed: Vec<u8>,
    /// English BIP-39 mnemonic phrase.
    pub mnemonic: String,
    /// Account address at derivation index 0 (`m/44'/73404'/0'`).
    pub base_address: Address,
}

impl KeyStore {
    /// Constructs a [`KeyStore`] from raw BIP-39 entropy bytes and sets `base_address` from
    /// account index 0, matching Go `keyStoreFromEntropy`.
    pub fn from_entropy(mut entropy: Vec<u8>) -> Result<Self, WalletError> {
        if !is_valid_entropy_len(entropy.len()) {
            entropy.zeroize();
            return Err(WalletError::InvalidEntropyLength);
        }
        let mnemonic_obj = match entropy_to_mnemonic(&entropy) {
            Ok(m) => m,
            Err(err) => {
                entropy.zeroize();
                return Err(err);
            }
        };

        let seed_obj = canonical_mnemonic_to_seed(&mnemonic_obj, "");
        let seed = seed_obj.to_vec();
        let mnemonic = mnemonic_obj.into_string();

        let mut ks = Self {
            entropy,
            seed,
            mnemonic,
            base_address: ZERO_ADDRESS,
        };

        let (_, kp) = ks.derive_for_index_path(0)?;
        ks.base_address = kp.address;
        Ok(ks)
    }

    /// Constructs a [`KeyStore`] from a valid English BIP-39 mnemonic phrase.
    pub fn from_mnemonic(mnemonic: &str) -> Result<Self, WalletError> {
        let entropy = entropy_from_mnemonic(mnemonic)?;
        Self::from_entropy(entropy)
    }

    /// Generates a fresh 128-bit (12-word) BIP-39 [`KeyStore`] from OS CSPRNG entropy.
    pub fn generate_128() -> Result<Self, WalletError> {
        Self::from_entropy(new_entropy(128)?)
    }

    /// Generates a fresh 256-bit (24-word) BIP-39 [`KeyStore`] from OS CSPRNG entropy.
    pub fn generate_256() -> Result<Self, WalletError> {
        Self::from_entropy(new_entropy(256)?)
    }

    /// Scrubs all secret material (`entropy`, `seed`, `mnemonic`) in place and resets
    /// `base_address` to [`ZERO_ADDRESS`], matching Go `KeyStore.Zero`.
    pub fn zero(&mut self) {
        self.zeroize();
    }

    /// The seed, unless the store is locked: the derivation takes an empty seed as well, and
    /// everybody can derive the keys of that one.
    fn unlocked_seed(&self) -> Result<&[u8], WalletError> {
        if self.entropy.is_empty() || self.seed.is_empty() {
            return Err(WalletError::KeyStoreLocked);
        }
        Ok(&self.seed)
    }

    /// Derives the [`KeyPair`] for explicit derivation path `ipath` and returns `(ipath, key)`.
    ///
    /// Mirrors Go `KeyStore.DeriveForFullPath`.
    pub fn derive_for_full_path(&self, ipath: &str) -> Result<(String, KeyPair), WalletError> {
        let key = derive_for_path(ipath, self.unlocked_seed()?)?;
        Ok((ipath.to_string(), key))
    }

    /// Derives the [`KeyPair`] for account `index` using `m/44'/73404'/{index}'`, returning
    /// `(path, key)`.
    ///
    /// Mirrors Go `KeyStore.DeriveForIndexPath`.
    pub fn derive_for_index_path(&self, index: u32) -> Result<(String, KeyPair), WalletError> {
        let key = derive_with_index(index, self.unlocked_seed()?)?;
        Ok((format_account_path(index), key))
    }

    /// Convenience shorthand returning just the [`KeyPair`] for account `index`.
    pub fn derive_for_index(&self, index: u32) -> Result<KeyPair, WalletError> {
        self.derive_for_index_path(index).map(|(_, key)| key)
    }

    /// Searches account indices `0..MAX_SEARCH_INDEX` (`0..128`) for `address`, returning
    /// `(key_pair, index)` or [`WalletError::AddressNotFound`].
    ///
    /// Mirrors Go `KeyStore.FindAddress`.
    pub fn find_address(&self, address: Address) -> Result<(KeyPair, u32), WalletError> {
        for index in 0..MAX_SEARCH_INDEX {
            let (_, key) = self.derive_for_index_path(index)?;
            if key.address == address {
                return Ok((key, index));
            }
        }
        Err(WalletError::AddressNotFound)
    }

    /// Encrypts the store's BIP-39 entropy into a password-protected [`KeyFile`] using
    /// Argon2id (`t=1, m=65536 KiB, p=4, out=32`) with a fresh 16-byte CSPRNG salt and
    /// AES-256-GCM with a fresh 12-byte CSPRNG nonce and AAD `"zenon"`.
    ///
    /// Returns [`WalletError::KeyStoreLocked`] if the store holds no valid BIP-39 entropy.
    /// The returned [`KeyFile`] has an empty `path`; the caller sets it before calling `write()`.
    pub fn encrypt(&self, password: &str) -> Result<KeyFile, WalletError> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        self.encrypt_at(password, timestamp)
    }

    /// [`KeyStore::encrypt`] with another time than the present one in the file.
    pub fn encrypt_at(&self, password: &str, timestamp: i64) -> Result<KeyFile, WalletError> {
        let salt = get_entropy_csprng(ARGON2_SALT_LEN);
        let nonce = get_entropy_csprng(GCM_NONCE_SIZE);
        self.encrypt_with_params(password, &salt, &nonce, timestamp)
    }

    /// Deterministic encryption variant accepting explicit `salt`, `nonce`, and `timestamp`
    /// for reproducible golden-vector testing against Go's `KeyFile` format.
    pub fn encrypt_with_params(
        &self,
        password: &str,
        salt: &[u8],
        nonce: &[u8],
        timestamp: i64,
    ) -> Result<KeyFile, WalletError> {
        if !is_valid_entropy_len(self.entropy.len()) {
            return Err(WalletError::KeyStoreLocked);
        }
        let derived_key = PasswordHash::derive(password.as_bytes(), salt)?;
        let cipher_data = aes_gcm_encrypt_with_nonce(&derived_key.password, &self.entropy, nonce)?;

        Ok(KeyFile {
            path: String::new(),
            base_address: self.base_address,
            crypto: CryptoParams {
                cipher_name: AES_MODE.to_string(),
                kdf: ARGON_NAME.to_string(),
                cipher_data,
                aes_nonce: nonce.to_vec(),
                argon2_params: Argon2Params {
                    salt: derived_key.salt.clone(),
                },
            },
            version: CRYPTO_STORE_VERSION,
            timestamp,
        })
    }
}

impl Zeroize for KeyStore {
    fn zeroize(&mut self) {
        self.entropy.zeroize();
        self.seed.zeroize();
        self.mnemonic.zeroize();
        self.base_address = ZERO_ADDRESS;
    }
}

impl Drop for KeyStore {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl ZeroizeOnDrop for KeyStore {}

impl fmt::Debug for KeyStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyStore")
            .field("base_address", &self.base_address)
            .field("entropy", &"[REDACTED]")
            .field("seed", &"[REDACTED]")
            .field("mnemonic", &"[REDACTED]")
            .finish()
    }
}
