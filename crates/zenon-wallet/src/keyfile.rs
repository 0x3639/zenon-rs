//! On-disk password-protected [`KeyFile`] JSON format, atomic 0600 writing, and decryption.
//!
//! Port of go-zenon-v1 `internal/wallet/keyfile.go` with Go's `encoding/json` case folding and HTML
//! escaping.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_common::encoding::hex::{decode_hex, encode_hex_prefixed};
use zenon_common::go_fs::{
    go_filepath_clean, go_mkdir_all_0700, go_read_file, go_rename, path_error,
};
use zenon_common::go_json::go_json_key_eq;
use zenon_common::types::{Address, ZERO_ADDRESS};
use zeroize::Zeroize;

use crate::crypto::{aes_gcm_decrypt, get_entropy_csprng, GCM_NONCE_SIZE, GCM_TAG_SIZE};
use crate::errors::WalletError;
use crate::keystore::KeyStore;
use crate::password::{PasswordHash, ARGON2_SALT_LEN};

/// Supported `KeyFile` schema version (`cryptoStoreVersion = 1`).
pub const CRYPTO_STORE_VERSION: i64 = 1;
/// Supported `KeyFile` cipher identifier (`aesMode = "aes-256-gcm"`).
pub const AES_MODE: &str = "aes-256-gcm";
/// Supported `KeyFile` KDF identifier (`argonName = "argon2.IDKey"`).
pub const ARGON_NAME: &str = "argon2.IDKey";

/// Serde codec matching `github.com/ethereum/go-ethereum/common/hexutil.Bytes`:
/// - Serializes as `"0x"` followed by lowercase hex (empty slice -> `"0x"`).
/// - Deserializes a JSON string (rejecting `null` and non-strings, matching `Bytes.UnmarshalJSON`),
///   accepting `""` or `"0x"`/`"0X"` as empty `Vec<u8>`, or `"0x"`/`"0X"`-prefixed even-length hex.
mod hex_bytes {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&encode_hex_prefixed(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(deserializer)?;
        if s.is_empty() {
            return Ok(Vec::new());
        }
        let rest = s
            .strip_prefix("0x")
            .or_else(|| s.strip_prefix("0X"))
            .ok_or_else(|| serde::de::Error::custom("hex string without 0x prefix"))?;
        decode_hex(rest).map_err(serde::de::Error::custom)
    }
}

struct HexBytesValue(Vec<u8>);

impl<'de> Deserialize<'de> for HexBytesValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        hex_bytes::deserialize(deserializer).map(Self)
    }
}

/// Encodes a JSON string with Go `encoding/json`'s default HTML-safe escaping
/// (`<` -> `\u003c`, `>` -> `\u003e`, `&` -> `\u0026`, U+2028 -> `\u2028`, U+2029 -> `\u2029`).
fn encode_go_json_string(s: &str) -> Result<String, serde_json::Error> {
    let raw = serde_json::to_string(s)?;
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(ch),
        }
    }
    Ok(out)
}

/// On-disk, password-protected form of a [`KeyStore`].
///
/// Mirrors Go `wallet.KeyFile` field-for-field and JSON tag-for-tag, including Go
/// `encoding/json` case-insensitive field matching and last-wins duplicate-key semantics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct KeyFile {
    /// File path this key file was scanned from or will be written to.
    ///
    /// Serialized under `"Path"` for informational purposes only; [`read_key_file`]
    /// always overwrites it with the caller-selected path.
    #[serde(rename = "Path")]
    pub path: String,

    /// Base account address (index 0) stored in the clear for identification.
    #[serde(rename = "baseAddress")]
    pub base_address: Address,

    /// Cipher, KDF, ciphertext, nonce, and Argon2 salt parameters.
    #[serde(rename = "crypto")]
    pub crypto: CryptoParams,

    /// Keyfile format version (must equal [`CRYPTO_STORE_VERSION`], i.e. `1`).
    #[serde(rename = "version")]
    pub version: i64,

    /// UTC Unix creation timestamp in seconds.
    #[serde(rename = "timestamp")]
    pub timestamp: i64,
}

/// Cryptographic parameters stored inside [`KeyFile::crypto`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CryptoParams {
    /// Cipher name (must be `"aes-256-gcm"`).
    #[serde(rename = "cipherName")]
    pub cipher_name: String,

    /// Key derivation function name (must be `"argon2.IDKey"`).
    #[serde(rename = "kdf")]
    pub kdf: String,

    /// AES-256-GCM ciphertext + 16-byte authentication tag (`0x`-hex in JSON).
    #[serde(rename = "cipherData", with = "hex_bytes")]
    pub cipher_data: Vec<u8>,

    /// 12-byte AES-256-GCM nonce (`0x`-hex in JSON).
    #[serde(rename = "nonce", with = "hex_bytes")]
    pub aes_nonce: Vec<u8>,

    /// Argon2id parameters (`salt`).
    #[serde(rename = "argon2Params")]
    pub argon2_params: Argon2Params,
}

/// Argon2id salt container stored inside [`CryptoParams::argon2_params`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Argon2Params {
    /// Random salt bytes (`0x`-hex in JSON).
    #[serde(rename = "salt", with = "hex_bytes")]
    pub salt: Vec<u8>,
}

trait GoMergeMap: Default {
    const EXPECTING: &'static str;

    fn merge_field<'de, A: MapAccess<'de>>(
        &mut self,
        key: &str,
        map: &mut A,
    ) -> Result<(), A::Error>;
}

struct GoMergeSeed<'a, T>(&'a mut T);

impl<'de, T: GoMergeMap> DeserializeSeed<'de> for GoMergeSeed<'_, T> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        struct MergeVisitor<'a, T>(&'a mut T);

        impl<'de, T: GoMergeMap> Visitor<'de> for MergeVisitor<'_, T> {
            type Value = ();

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(T::EXPECTING)
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
                Ok(())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
                while let Some(key) = map.next_key::<String>()? {
                    self.0.merge_field(&key, &mut map)?;
                }
                Ok(())
            }
        }

        deserializer.deserialize_any(MergeVisitor(self.0))
    }
}

fn deserialize_go_map<'de, D: Deserializer<'de>, T: GoMergeMap>(
    deserializer: D,
) -> Result<T, D::Error> {
    let mut out = T::default();
    GoMergeSeed(&mut out).deserialize(deserializer)?;
    Ok(out)
}

impl GoMergeMap for Argon2Params {
    const EXPECTING: &'static str = "argon2Params object or null";

    fn merge_field<'de, A: MapAccess<'de>>(
        &mut self,
        key: &str,
        map: &mut A,
    ) -> Result<(), A::Error> {
        if go_json_key_eq(key, "salt") {
            self.salt = map.next_value::<HexBytesValue>()?.0;
        } else {
            let _ = map.next_value::<IgnoredAny>()?;
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for Argon2Params {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_go_map(deserializer)
    }
}

impl GoMergeMap for CryptoParams {
    const EXPECTING: &'static str = "crypto object or null";

    fn merge_field<'de, A: MapAccess<'de>>(
        &mut self,
        key: &str,
        map: &mut A,
    ) -> Result<(), A::Error> {
        if go_json_key_eq(key, "cipherName") {
            if let Some(v) = map.next_value::<Option<String>>()? {
                self.cipher_name = v;
            }
        } else if go_json_key_eq(key, "kdf") {
            if let Some(v) = map.next_value::<Option<String>>()? {
                self.kdf = v;
            }
        } else if go_json_key_eq(key, "cipherData") {
            self.cipher_data = map.next_value::<HexBytesValue>()?.0;
        } else if go_json_key_eq(key, "nonce") {
            self.aes_nonce = map.next_value::<HexBytesValue>()?.0;
        } else if go_json_key_eq(key, "argon2Params") {
            map.next_value_seed(GoMergeSeed(&mut self.argon2_params))?;
        } else {
            let _ = map.next_value::<IgnoredAny>()?;
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for CryptoParams {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_go_map(deserializer)
    }
}

impl GoMergeMap for KeyFile {
    const EXPECTING: &'static str = "KeyFile object or null";

    fn merge_field<'de, A: MapAccess<'de>>(
        &mut self,
        key: &str,
        map: &mut A,
    ) -> Result<(), A::Error> {
        if go_json_key_eq(key, "Path") {
            if let Some(v) = map.next_value::<Option<String>>()? {
                self.path = v;
            }
        } else if go_json_key_eq(key, "baseAddress") {
            if let Some(v) = map.next_value::<Option<Address>>()? {
                self.base_address = v;
            }
        } else if go_json_key_eq(key, "crypto") {
            map.next_value_seed(GoMergeSeed(&mut self.crypto))?;
        } else if go_json_key_eq(key, "version") {
            if let Some(v) = map.next_value::<Option<i64>>()? {
                self.version = v;
            }
        } else if go_json_key_eq(key, "timestamp") {
            if let Some(v) = map.next_value::<Option<i64>>()? {
                self.timestamp = v;
            }
        } else {
            let _ = map.next_value::<IgnoredAny>()?;
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for KeyFile {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_go_map(deserializer)
    }
}

/// Parses a [`KeyFile`] from raw JSON bytes, setting `path` to the authoritative caller path
/// (ignoring any `"Path"` embedded in the JSON). The values are checked by [`KeyFile::decrypt`].
pub fn parse_key_file(json_bytes: &[u8], path: impl Into<String>) -> Result<KeyFile, WalletError> {
    let mut kf: KeyFile = serde_json::from_slice(json_bytes)?;
    kf.path = path.into();
    Ok(kf)
}

/// Reads and parses the keyfile at `path` like [`parse_key_file`] (go-zenon-v1
/// `wallet.ReadKeyFile`). Errors of the file have Go's text.
pub fn read_key_file(path: impl AsRef<Path>) -> Result<KeyFile, WalletError> {
    let path = path.as_ref().to_string_lossy();
    if path.is_empty() {
        return Err(WalletError::EmptyKeyFilePath);
    }
    let path = go_filepath_clean(&path);
    parse_key_file(&go_read_file(Path::new(&path))?, path)
}

/// RAII cleanup guard removing a staged temporary keyfile if writing or renaming fails.
struct TempFileGuard {
    path: PathBuf,
    active: bool,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Creates a new `0600` file `.keyfile-<number>.tmp` in `dir` (Go `os.CreateTemp`).
fn create_temp_key_file(dir: &Path) -> io::Result<(File, TempFileGuard)> {
    for _ in 0..10_000 {
        let mut number = [0; 4];
        number.copy_from_slice(&get_entropy_csprng(4));
        let name = format!(".keyfile-{}.tmp", u32::from_le_bytes(number));
        let candidate = dir.join(name);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(file) => {
                return Ok((
                    file,
                    TempFileGuard {
                        path: candidate,
                        active: true,
                    },
                ));
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(path_error("open", &candidate, &err)),
        }
    }
    let exists = io::Error::new(io::ErrorKind::AlreadyExists, "file already exists");
    Err(path_error(
        "createtemp",
        &dir.join(".keyfile-*.tmp"),
        &exists,
    ))
}

impl KeyFile {
    /// Serializes the key file as 4-space-indented HTML-escaped JSON matching Go's
    /// `json.MarshalIndent(kf, "", "    ")`.
    pub fn to_json_pretty(&self) -> Result<String, WalletError> {
        let path_json = encode_go_json_string(&self.path)?;
        let cipher_json = encode_go_json_string(&self.crypto.cipher_name)?;
        let kdf_json = encode_go_json_string(&self.crypto.kdf)?;
        let cipher_data = encode_hex_prefixed(&self.crypto.cipher_data);
        let nonce = encode_hex_prefixed(&self.crypto.aes_nonce);
        let salt = encode_hex_prefixed(&self.crypto.argon2_params.salt);

        Ok(format!(
            "{{\n    \"Path\": {path_json},\n    \"baseAddress\": \"{}\",\n    \"crypto\": {{\n        \"cipherName\": {cipher_json},\n        \"kdf\": {kdf_json},\n        \"cipherData\": \"{cipher_data}\",\n        \"nonce\": \"{nonce}\",\n        \"argon2Params\": {{\n            \"salt\": \"{salt}\"\n        }}\n    }},\n    \"version\": {},\n    \"timestamp\": {}\n}}",
            self.base_address, self.version, self.timestamp
        ))
    }

    /// Atomically writes the key file with mode `0600` to `path`, or to `self.path` if `path` is
    /// empty, and creates missing directories (go-zenon-v1 `KeyFile.Write`).
    ///
    /// The cleaned path becomes `self.path`. An existing file or symlink there is replaced. As in
    /// Go, a directory that cannot be synced after the rename is not an error.
    pub fn write(&mut self, path: &str) -> Result<(), WalletError> {
        let path = if path.is_empty() { &self.path } else { path };
        if path.is_empty() {
            return Err(WalletError::EmptyKeyFilePath);
        }
        let clean_path = go_filepath_clean(path);
        let dir = match Path::new(&clean_path).parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir,
            Some(_) => Path::new("."),
            None => Path::new(&clean_path),
        };
        go_mkdir_all_0700(dir)?;

        let to_write = Self {
            path: clean_path.clone(),
            ..self.clone()
        };
        let json_str = to_write.to_json_pretty()?;
        let (mut file, mut guard) = create_temp_key_file(dir)?;
        file.write_all(json_str.as_bytes())
            .map_err(|err| path_error("write", &guard.path, &err))?;
        file.sync_all()
            .map_err(|err| path_error("sync", &guard.path, &err))?;
        drop(file);
        go_rename(&guard.path, Path::new(&clean_path))?;
        guard.active = false;

        if let Ok(dir) = File::open(dir) {
            let _ = dir.sync_all();
        }
        self.path = clean_path;
        Ok(())
    }

    /// Checks everything that can be checked without the password, so that a damaged file is
    /// refused before the slow key derivation (go-zenon-v1 `KeyFile.ValidateHeader`).
    pub fn validate_header(&self) -> Result<(), WalletError> {
        if self.version != CRYPTO_STORE_VERSION {
            return Err(WalletError::KeyFileInvalidVersion);
        }
        if self.crypto.cipher_name != AES_MODE {
            return Err(WalletError::KeyFileInvalidCipher);
        }
        if self.crypto.kdf != ARGON_NAME {
            return Err(WalletError::KeyFileInvalidKdf);
        }
        if self.crypto.aes_nonce.len() != GCM_NONCE_SIZE {
            return Err(WalletError::KeyFileInvalidNonce);
        }
        if self.crypto.argon2_params.salt.len() != ARGON2_SALT_LEN {
            return Err(WalletError::KeyFileInvalidSalt);
        }
        if self.crypto.cipher_data.len() < GCM_TAG_SIZE {
            return Err(WalletError::KeyFileInvalidCipherData);
        }
        Ok(())
    }

    /// Decrypts the key file using `password` and recovers its [`KeyStore`] (go-zenon-v1
    /// `KeyFile.Decrypt`).
    ///
    /// A zero `base_address` is accepted; any other must be the address of the recovered key.
    pub fn decrypt(&self, password: &str) -> Result<KeyStore, WalletError> {
        self.validate_header()?;

        let derived_key = PasswordHash::from_json(password, &self.crypto.argon2_params)?;
        let mut entropy = aes_gcm_decrypt(
            &derived_key.password,
            &self.crypto.cipher_data,
            &self.crypto.aes_nonce,
        )
        .map_err(|_| WalletError::WrongPassword)?;

        let ks_res = KeyStore::from_entropy(std::mem::take(&mut entropy));
        entropy.zeroize();
        let mut ks = ks_res?;

        if self.base_address != ZERO_ADDRESS && self.base_address != ks.base_address {
            ks.zero();
            return Err(WalletError::KeyFileAddressMismatch);
        }

        Ok(ks)
    }
}
