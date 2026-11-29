//! On-disk password-protected [`KeyFile`] JSON format, atomic 0600 writing, and decryption.
//!
//! 1:1 port of Go `wallet/keyfile.go`.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::ser::{CharEscape, Formatter, PrettyFormatter};
use zenon_common::types::{Address, ZERO_ADDRESS};
use zeroize::Zeroize;

use crate::crypto::{aes_gcm_decrypt, GCM_NONCE_SIZE};
use crate::errors::WalletError;
use crate::keystore::KeyStore;
use crate::password::PasswordHash;

/// Supported `KeyFile` schema version (`cryptoStoreVersion = 1`).
pub const CRYPTO_STORE_VERSION: i64 = 1;
/// Supported `KeyFile` cipher identifier (`aesMode = "aes-256-gcm"`).
pub const AES_MODE: &str = "aes-256-gcm";
/// Supported `KeyFile` KDF identifier (`argonName = "argon2.IDKey"`).
pub const ARGON_NAME: &str = "argon2.IDKey";

/// Matches Go `encoding/json`'s `strings.EqualFold` against pure-ASCII struct field tags
/// (ASCII case-insensitivity plus Unicode simple case-folding of U+212A `K` -> `k` and
/// U+017F `ſ` -> `s`).
fn go_equal_fold_ascii(input: &str, ascii_tag: &str) -> bool {
    let mut input_chars = input.chars();
    for tag_byte in ascii_tag.bytes() {
        let Some(ch) = input_chars.next() else {
            return false;
        };
        let folded = match ch {
            '\u{212A}' => b'k',
            '\u{017F}' => b's',
            c if c.is_ascii() => (c as u8).to_ascii_lowercase(),
            _ => return false,
        };
        if folded != tag_byte.to_ascii_lowercase() {
            return false;
        }
    }
    input_chars.next().is_none()
}

/// Serde codec matching `github.com/ethereum/go-ethereum/common/hexutil.Bytes`:
/// - Serializes as `"0x"` followed by lowercase hex (empty slice -> `"0x"`).
/// - Deserializes a JSON string (rejecting `null` and non-strings, matching `Bytes.UnmarshalJSON`),
///   accepting `""` or `"0x"`/`"0X"` as empty `Vec<u8>`, or `"0x"`/`"0X"`-prefixed even-length hex.
mod hex_bytes {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = String::with_capacity(2 + bytes.len() * 2);
        s.push_str("0x");
        s.push_str(&hex::encode(bytes));
        serializer.serialize_str(&s)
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
        hex::decode(rest).map_err(serde::de::Error::custom)
    }
}

/// Wrapper implementing `Deserialize` via `hex_bytes::deserialize` for use inside `MapAccess`.
struct HexBytesValue(Vec<u8>);

impl<'de> Deserialize<'de> for HexBytesValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        hex_bytes::deserialize(deserializer).map(Self)
    }
}

/// `serde_json` formatter matching Go's `encoding/json.MarshalIndent(kf, "", "    ")`,
/// including Go's default HTML-safe string escaping (`<` -> `\u003c`, `>` -> `\u003e`,
/// `&` -> `\u0026`, U+2028 -> `\u2028`, U+2029 -> `\u2029`).
struct GoHtmlPrettyFormatter<'a>(PrettyFormatter<'a>);

impl Formatter for GoHtmlPrettyFormatter<'_> {
    fn write_null<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.write_null(writer)
    }
    fn write_bool<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: bool) -> io::Result<()> {
        self.0.write_bool(writer, value)
    }
    fn write_i8<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i8) -> io::Result<()> {
        self.0.write_i8(writer, value)
    }
    fn write_i16<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i16) -> io::Result<()> {
        self.0.write_i16(writer, value)
    }
    fn write_i32<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i32) -> io::Result<()> {
        self.0.write_i32(writer, value)
    }
    fn write_i64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i64) -> io::Result<()> {
        self.0.write_i64(writer, value)
    }
    fn write_i128<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i128) -> io::Result<()> {
        self.0.write_i128(writer, value)
    }
    fn write_u8<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u8) -> io::Result<()> {
        self.0.write_u8(writer, value)
    }
    fn write_u16<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u16) -> io::Result<()> {
        self.0.write_u16(writer, value)
    }
    fn write_u32<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u32) -> io::Result<()> {
        self.0.write_u32(writer, value)
    }
    fn write_u64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u64) -> io::Result<()> {
        self.0.write_u64(writer, value)
    }
    fn write_u128<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u128) -> io::Result<()> {
        self.0.write_u128(writer, value)
    }
    fn write_f32<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f32) -> io::Result<()> {
        self.0.write_f32(writer, value)
    }
    fn write_f64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        self.0.write_f64(writer, value)
    }
    fn write_number_str<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        value: &str,
    ) -> io::Result<()> {
        self.0.write_number_str(writer, value)
    }
    fn begin_string<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_string(writer)
    }
    fn end_string<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_string(writer)
    }
    fn write_string_fragment<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        let mut start = 0;
        for (idx, ch) in fragment.char_indices() {
            let escaped = match ch {
                '<' => "\\u003c",
                '>' => "\\u003e",
                '&' => "\\u0026",
                '\u{2028}' => "\\u2028",
                '\u{2029}' => "\\u2029",
                _ => continue,
            };
            if idx > start {
                writer.write_all(&fragment.as_bytes()[start..idx])?;
            }
            writer.write_all(escaped.as_bytes())?;
            start = idx + ch.len_utf8();
        }
        if start < fragment.len() {
            writer.write_all(&fragment.as_bytes()[start..])?;
        }
        Ok(())
    }
    fn write_char_escape<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        char_escape: CharEscape,
    ) -> io::Result<()> {
        self.0.write_char_escape(writer, char_escape)
    }
    fn begin_array<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_array(writer)
    }
    fn end_array<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_array(writer)
    }
    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.0.begin_array_value(writer, first)
    }
    fn end_array_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_array_value(writer)
    }
    fn begin_object<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_object(writer)
    }
    fn end_object<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_object(writer)
    }
    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.0.begin_object_key(writer, first)
    }
    fn end_object_key<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_object_key(writer)
    }
    fn begin_object_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_object_value(writer)
    }
    fn end_object_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_object_value(writer)
    }
    fn write_raw_fragment<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        self.0.write_raw_fragment(writer, fragment)
    }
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

struct Argon2ParamsMergeSeed<'a>(&'a mut Argon2Params);

impl<'de> DeserializeSeed<'de> for Argon2ParamsMergeSeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        struct Argon2ParamsVisitor<'a>(&'a mut Argon2Params);

        impl<'de> Visitor<'de> for Argon2ParamsVisitor<'_> {
            type Value = ();

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("argon2Params object or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
                // Go encoding/json treats `null` for a struct as a no-op.
                Ok(())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
                while let Some(key) = map.next_key::<String>()? {
                    if go_equal_fold_ascii(&key, "salt") {
                        self.0.salt = map.next_value::<HexBytesValue>()?.0;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(())
            }
        }

        deserializer.deserialize_any(Argon2ParamsVisitor(self.0))
    }
}

impl<'de> Deserialize<'de> for Argon2Params {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut out = Self::default();
        Argon2ParamsMergeSeed(&mut out).deserialize(deserializer)?;
        Ok(out)
    }
}

struct CryptoParamsMergeSeed<'a>(&'a mut CryptoParams);

impl<'de> DeserializeSeed<'de> for CryptoParamsMergeSeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        struct CryptoParamsVisitor<'a>(&'a mut CryptoParams);

        impl<'de> Visitor<'de> for CryptoParamsVisitor<'_> {
            type Value = ();

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("crypto object or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
                // Go encoding/json treats `null` for a struct as a no-op.
                Ok(())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
                while let Some(key) = map.next_key::<String>()? {
                    if go_equal_fold_ascii(&key, "cipherName") {
                        if let Some(v) = map.next_value::<Option<String>>()? {
                            self.0.cipher_name = v;
                        }
                    } else if go_equal_fold_ascii(&key, "kdf") {
                        if let Some(v) = map.next_value::<Option<String>>()? {
                            self.0.kdf = v;
                        }
                    } else if go_equal_fold_ascii(&key, "cipherData") {
                        self.0.cipher_data = map.next_value::<HexBytesValue>()?.0;
                    } else if go_equal_fold_ascii(&key, "nonce") {
                        self.0.aes_nonce = map.next_value::<HexBytesValue>()?.0;
                    } else if go_equal_fold_ascii(&key, "argon2Params") {
                        map.next_value_seed(Argon2ParamsMergeSeed(&mut self.0.argon2_params))?;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(())
            }
        }

        deserializer.deserialize_any(CryptoParamsVisitor(self.0))
    }
}

impl<'de> Deserialize<'de> for CryptoParams {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut out = Self::default();
        CryptoParamsMergeSeed(&mut out).deserialize(deserializer)?;
        Ok(out)
    }
}

impl<'de> Deserialize<'de> for KeyFile {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyFileVisitor;

        impl<'de> Visitor<'de> for KeyFileVisitor {
            type Value = KeyFile;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("KeyFile object or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<KeyFile, E> {
                // Go encoding/json treats top-level `null` as a no-op, leaving KeyFile{}.
                Ok(KeyFile::default())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<KeyFile, A::Error> {
                let mut kf = KeyFile::default();
                while let Some(key) = map.next_key::<String>()? {
                    if go_equal_fold_ascii(&key, "Path") {
                        if let Some(v) = map.next_value::<Option<String>>()? {
                            kf.path = v;
                        }
                    } else if go_equal_fold_ascii(&key, "baseAddress") {
                        if let Some(v) = map.next_value::<Option<Address>>()? {
                            kf.base_address = v;
                        }
                    } else if go_equal_fold_ascii(&key, "crypto") {
                        map.next_value_seed(CryptoParamsMergeSeed(&mut kf.crypto))?;
                    } else if go_equal_fold_ascii(&key, "version") {
                        if let Some(v) = map.next_value::<Option<i64>>()? {
                            kf.version = v;
                        }
                    } else if go_equal_fold_ascii(&key, "timestamp") {
                        if let Some(v) = map.next_value::<Option<i64>>()? {
                            kf.timestamp = v;
                        }
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(kf)
            }
        }

        deserializer.deserialize_any(KeyFileVisitor)
    }
}

/// Parses and validates a [`KeyFile`] from raw JSON bytes, setting `path` to the
/// authoritative scanned/caller path (ignoring any `"Path"` embedded in the JSON).
pub fn parse_key_file(json_bytes: &[u8], path: impl Into<String>) -> Result<KeyFile, WalletError> {
    let mut kf: KeyFile = serde_json::from_slice(json_bytes)?;
    // The scanned/caller path always wins over any serialized value.
    kf.path = path.into();

    if kf.version != CRYPTO_STORE_VERSION {
        return Err(WalletError::KeyFileInvalidVersion);
    }
    if kf.crypto.cipher_name != AES_MODE {
        return Err(WalletError::KeyFileInvalidCipher);
    }
    if kf.crypto.kdf != ARGON_NAME {
        return Err(WalletError::KeyFileInvalidKdf);
    }
    if kf.crypto.aes_nonce.len() != GCM_NONCE_SIZE {
        return Err(WalletError::KeyFileInvalidNonce);
    }
    Ok(kf)
}

/// Reads, JSON-decodes, and validates the key file at `path`, recording `path` on the
/// returned [`KeyFile`] (ignoring any `"Path"` serialized inside the file).
///
/// Mirrors Go `wallet.ReadKeyFile`.
pub fn read_key_file(path: impl AsRef<Path>) -> Result<KeyFile, WalletError> {
    let path_ref = path.as_ref();
    let bytes = fs::read(path_ref)?;
    let path_str = path_ref.to_string_lossy().into_owned();
    parse_key_file(&bytes, path_str)
}

impl KeyFile {
    /// Serializes the key file as 4-space-indented HTML-escaped JSON matching Go's
    /// `json.MarshalIndent(kf, "", "    ")`.
    pub fn to_json_pretty(&self) -> Result<String, WalletError> {
        let mut buf = Vec::new();
        let formatter = GoHtmlPrettyFormatter(PrettyFormatter::with_indent(b"    "));
        let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
        self.serialize(&mut ser)?;
        Ok(String::from_utf8(buf).expect("serde_json always emits valid UTF-8"))
    }

    /// Atomically writes the key file as 4-space-indented JSON to `self.path` with mode `0600`.
    ///
    /// Mirrors Go `KeyFile.Write`:
    /// 1. Creates a temporary `.keyfile-*.tmp` file (mode `0600`) in `key_file_dir(&self.path)`
    ///    without lexically cleaning `..` across symlinks.
    /// 2. Writes JSON, calls `sync_all()`, closes the handle, and atomically renames over
    ///    `self.path` (replacing any symlink or broadly-readable existing file).
    /// 3. Syncs the parent directory on Unix; if directory sync fails with a real error
    ///    (anything other than `EINVAL`/`ENOTSUP`/`EOPNOTSUPP`/`ENOSYS`), returns
    ///    [`WalletError::KeyFileNotDurable`] wrapping the underlying `io::Error`.
    pub fn write(&self) -> Result<(), WalletError> {
        let json_str = self.to_json_pretty()?;
        let dir = key_file_dir(&self.path);

        let mut tmp = tempfile::Builder::new()
            .prefix(".keyfile-")
            .suffix(".tmp")
            .tempfile_in(&dir)?;

        tmp.as_file_mut().write_all(json_str.as_bytes())?;
        tmp.as_file().sync_all()?;

        let temp_path = tmp.into_temp_path();
        temp_path.persist(&self.path).map_err(|e| e.error)?;

        if let Err(err) = sync_dir(&dir) {
            return Err(WalletError::KeyFileNotDurable {
                path: PathBuf::from(&self.path),
                source: err,
            });
        }
        Ok(())
    }

    /// Decrypts the key file using `password` and recovers its [`KeyStore`].
    ///
    /// Mirrors Go `KeyFile.Decrypt`:
    /// 1. Validates `aes_nonce.len() == 12` **before** running Argon2id (`WalletError::KeyFileInvalidNonce`).
    /// 2. Stretches `password` with Argon2id and the stored salt.
    /// 3. Opens the AES-256-GCM ciphertext; authentication failure returns [`WalletError::WrongPassword`].
    /// 4. Rebuilds [`KeyStore`] from recovered entropy.
    /// 5. Rejects a non-zero cleartext `base_address` that mismatches the derived address
    ///    ([`WalletError::KeyFileAddressMismatch`]), scrubbing the temporary store first.
    ///    A zero `base_address` (`Address::ZERO`) is accepted.
    pub fn decrypt(&self, password: &str) -> Result<KeyStore, WalletError> {
        if self.crypto.aes_nonce.len() != GCM_NONCE_SIZE {
            return Err(WalletError::KeyFileInvalidNonce);
        }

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

    /// Reports whether `self` and `other` hold the same encrypted key under the same
    /// parameters, matching Go `sameEncryptedKey` in `wallet/manager.go`.
    pub(crate) fn same_encrypted_key(&self, other: &KeyFile) -> bool {
        self.base_address == other.base_address
            && self.version == other.version
            && self.crypto.cipher_name == other.crypto.cipher_name
            && self.crypto.kdf == other.crypto.kdf
            && self.crypto.cipher_data == other.crypto.cipher_data
            && self.crypto.aes_nonce == other.crypto.aes_nonce
            && self.crypto.argon2_params.salt == other.crypto.argon2_params.salt
    }
}

/// Returns the directory `path` lives in exactly as `path` spells it (without lexical cleaning),
/// matching Go `keyFileDir` in `wallet/keyfile.go`.
#[cfg(not(windows))]
pub(crate) fn key_file_dir(path: &str) -> String {
    match path.rfind('/') {
        Some(idx) => path[..=idx].to_string(),
        None => ".".to_string(),
    }
}

/// Windows equivalent of Go `keyFileDir` (handling drive-relative paths like `C:wallet` -> `C:.`).
#[cfg(windows)]
pub(crate) fn key_file_dir(path: &str) -> String {
    let vol_len = windows_volume_name_len(path);
    let rest = &path[vol_len..];
    match rest.rfind(['/', '\\']) {
        Some(idx) => path[..vol_len + idx + 1].to_string(),
        None => format!("{}.", &path[..vol_len]),
    }
}

#[cfg(windows)]
fn windows_volume_name_len(path: &str) -> usize {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return 2;
    }
    if bytes.len() >= 5 && matches!(bytes[0], b'\\' | b'/') && matches!(bytes[1], b'\\' | b'/') {
        let rest = &path[2..];
        if let Some(host_end) = rest.find(['\\', '/']) {
            if host_end > 0 {
                let after_host = &rest[host_end + 1..];
                if let Some(share_end) = after_host.find(['\\', '/']) {
                    if share_end > 0 {
                        return 2 + host_end + 1 + share_end;
                    }
                } else if !after_host.is_empty() {
                    return path.len();
                }
            }
        }
    }
    0
}

/// Syncs `dir` so a rename into it survives a crash, matching Go `syncDir`.
#[cfg(not(windows))]
fn sync_dir(dir: &str) -> io::Result<()> {
    let d = File::open(dir)?;
    let res = d.sync_all();
    drop(d);
    match res {
        Ok(()) => Ok(()),
        Err(err) if dir_sync_unsupported(&err) => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(windows)]
fn sync_dir(_dir: &str) -> io::Result<()> {
    Ok(())
}

/// Reports whether an error from syncing a directory means the filesystem cannot sync
/// directories at all (`EINVAL`, `ENOTSUP`, `EOPNOTSUPP`, `ENOSYS`), matching Go
/// `dirSyncUnsupported`.
pub(crate) fn dir_sync_unsupported(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
    )
}
