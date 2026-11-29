//! In-memory decrypted BIP-39 [`KeyStore`] and BIP-39 entropy/mnemonic/seed helpers.
//!
//! 1:1 port of Go `wallet/keystore.go` with `Zeroize` + `ZeroizeOnDrop` secret scrubbing.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use bip39::{Language, Mnemonic};
use zenon_common::types::{Address, ZERO_ADDRESS};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::crypto::{aes_gcm_encrypt, aes_gcm_encrypt_with_nonce, get_entropy_csprng};
use crate::derivation::{derive_for_path, derive_with_index, format_account_path};
use crate::errors::WalletError;
use crate::keyfile::{
    Argon2Params, CryptoParams, KeyFile, AES_MODE, ARGON_NAME, CRYPTO_STORE_VERSION,
};
use crate::keypair::KeyPair;
use crate::password::{derive_argon2id_key, PasswordHash};

/// Fixed upper bound for [`KeyStore::find_address`], matching Go `maxSearchIndex = 128`.
pub const MAX_SEARCH_INDEX: u32 = 128;

/// Generates `bit_size` bits of cryptographically secure BIP-39 entropy.
///
/// Valid bit sizes are 128, 160, 192, 224, and 256 (matching `go-bip39.NewEntropy`).
pub fn new_entropy(bit_size: usize) -> Result<Vec<u8>, WalletError> {
    if !(128..=256).contains(&bit_size) || !bit_size.is_multiple_of(32) {
        return Err(WalletError::Bip39(format!(
            "invalid entropy bit size {bit_size}: must be a multiple of 32 in 128..=256"
        )));
    }
    Ok(get_entropy_csprng(bit_size / 8))
}

/// Encodes raw BIP-39 entropy bytes (16, 20, 24, 28, or 32 bytes) into an English mnemonic phrase.
pub fn new_mnemonic(entropy: &[u8]) -> Result<String, WalletError> {
    let m = Mnemonic::from_entropy_in(Language::English, entropy)
        .map_err(|e| WalletError::Bip39(e.to_string()))?;
    Ok(m.to_string())
}

/// Decodes and validates an English BIP-39 mnemonic phrase back into its raw entropy bytes.
pub fn entropy_from_mnemonic(mnemonic: &str) -> Result<Vec<u8>, WalletError> {
    let m = Mnemonic::parse_in(Language::English, mnemonic)
        .map_err(|e| WalletError::Bip39(e.to_string()))?;
    Ok(m.to_entropy())
}

/// Derives the 64-byte BIP-39 seed from an English mnemonic phrase and passphrase.
pub fn seed_from_mnemonic(mnemonic: &str, passphrase: &str) -> Result<Vec<u8>, WalletError> {
    let m = Mnemonic::parse_in(Language::English, mnemonic)
        .map_err(|e| WalletError::Bip39(e.to_string()))?;
    let mut seed = m.to_seed(passphrase);
    let out = seed.to_vec();
    seed.zeroize();
    Ok(out)
}

/// Reports whether `mnemonic` is a valid English BIP-39 mnemonic (word list + checksum).
pub fn is_mnemonic_valid(mnemonic: &str) -> bool {
    Mnemonic::parse_in(Language::English, mnemonic).is_ok()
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
        let mnemonic_obj = match Mnemonic::from_entropy_in(Language::English, &entropy) {
            Ok(m) => m,
            Err(err) => {
                entropy.zeroize();
                return Err(WalletError::Bip39(err.to_string()));
            }
        };

        let mut seed_arr = mnemonic_obj.to_seed("");
        let seed = seed_arr.to_vec();
        seed_arr.zeroize();
        let mnemonic = mnemonic_obj.to_string();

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

    /// Derives the [`KeyPair`] for explicit derivation path `ipath` and returns `(ipath, key)`.
    ///
    /// Mirrors Go `KeyStore.DeriveForFullPath`.
    pub fn derive_for_full_path(&self, ipath: &str) -> Result<(String, KeyPair), WalletError> {
        let key = derive_for_path(ipath, &self.seed)?;
        Ok((ipath.to_string(), key))
    }

    /// Derives the [`KeyPair`] for account `index` using `m/44'/73404'/{index}'`, returning
    /// `(path, key)`.
    ///
    /// Mirrors Go `KeyStore.DeriveForIndexPath`.
    pub fn derive_for_index_path(&self, index: u32) -> Result<(String, KeyPair), WalletError> {
        self.derive_for_full_path(&format_account_path(index))
    }

    /// Convenience shorthand returning just the [`KeyPair`] for account `index`.
    pub fn derive_for_index(&self, index: u32) -> Result<KeyPair, WalletError> {
        derive_with_index(index, &self.seed)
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
    /// Returns [`WalletError::KeyStoreNoEntropy`] if the store holds no valid BIP-39 entropy.
    /// The returned [`KeyFile`] has an empty `path`; the caller sets it before calling `write()`.
    pub fn encrypt(&self, password: &str) -> Result<KeyFile, WalletError> {
        if Mnemonic::from_entropy_in(Language::English, &self.entropy).is_err() {
            return Err(WalletError::KeyStoreNoEntropy);
        }

        let derived_key = PasswordHash::from_password(password)?;
        let (cipher_data, nonce) = aes_gcm_encrypt(&derived_key.password, &self.entropy)?;

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;

        Ok(KeyFile {
            path: String::new(),
            base_address: self.base_address,
            crypto: CryptoParams {
                cipher_name: AES_MODE.to_string(),
                kdf: ARGON_NAME.to_string(),
                cipher_data,
                aes_nonce: nonce,
                argon2_params: Argon2Params {
                    salt: derived_key.salt.clone(),
                },
            },
            version: CRYPTO_STORE_VERSION,
            timestamp,
        })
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
        if Mnemonic::from_entropy_in(Language::English, &self.entropy).is_err() {
            return Err(WalletError::KeyStoreNoEntropy);
        }

        let mut derived_key = derive_argon2id_key(password.as_bytes(), salt)?;
        let cipher_res = aes_gcm_encrypt_with_nonce(&derived_key, &self.entropy, nonce);
        derived_key.zeroize();
        let cipher_data = cipher_res?;

        Ok(KeyFile {
            path: String::new(),
            base_address: self.base_address,
            crypto: CryptoParams {
                cipher_name: AES_MODE.to_string(),
                kdf: ARGON_NAME.to_string(),
                cipher_data,
                aes_nonce: nonce.to_vec(),
                argon2_params: Argon2Params {
                    salt: salt.to_vec(),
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
