//! Hand-rolled BIP-39 English mnemonic & PBKDF2-HMAC-SHA512 seed derivation (`#13` dep purge).
//!
//! Matches `github.com/tyler-smith/go-bip39` byte-for-byte with `Zeroize` + `ZeroizeOnDrop`
//! wrappers for sensitive entropy, mnemonic, and 64-byte seed buffers.

use std::fmt;
use std::sync::LazyLock;

use hmac::{Hmac, Mac};
use sha2::Sha512;
use zenon_common::crypto::hash_sha256_bytes;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::errors::WalletError;

type HmacSha512 = Hmac<Sha512>;

const WORD_COUNT: usize = 2048;
const PBKDF2_ITERATIONS: usize = 2048;
const RAW_WORDLIST: &str = include_str!("bip39_english.txt");

static WORDLIST: LazyLock<[&'static str; WORD_COUNT]> = LazyLock::new(|| {
    let mut words = [""; WORD_COUNT];
    let mut idx = 0usize;
    for line in RAW_WORDLIST.lines() {
        if !line.is_empty() {
            words[idx] = line;
            idx += 1;
        }
    }
    assert_eq!(
        idx, WORD_COUNT,
        "BIP-39 English wordlist must contain 2048 words"
    );
    words
});

macro_rules! impl_redacted_debug {
    ($($ty:ident),+ $(,)?) => {
        $(
            impl fmt::Debug for $ty {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.debug_tuple(stringify!($ty)).field(&"[REDACTED]").finish()
                }
            }
        )+
    };
}

/// Zeroize-on-drop wrapper around raw BIP-39 entropy bytes (`16 | 20 | 24 | 28 | 32` bytes).
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Entropy(Vec<u8>);

impl Entropy {
    /// Borrows the raw entropy bytes.
    #[inline]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Consumes the wrapper and returns the inner byte vector.
    #[inline]
    #[must_use]
    pub fn into_vec(mut self) -> Vec<u8> {
        std::mem::take(&mut self.0)
    }
}

/// Zeroize-on-drop wrapper around a canonical English BIP-39 mnemonic phrase.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Mnemonic(String);

impl Mnemonic {
    /// Borrows the canonical space-separated mnemonic string.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consumes the wrapper and returns the inner mnemonic string.
    #[inline]
    #[must_use]
    pub fn into_string(mut self) -> String {
        std::mem::take(&mut self.0)
    }
}

/// Zeroize-on-drop wrapper around a 64-byte BIP-39 PBKDF2-HMAC-SHA512 seed.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Seed([u8; 64]);

impl Seed {
    /// Borrows the 64-byte seed array.
    #[inline]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 64] {
        &self.0
    }

    /// Copies the 64-byte seed into a `Vec<u8>`.
    #[inline]
    #[must_use]
    pub fn to_vec(&self) -> Vec<u8> {
        self.0.to_vec()
    }
}

impl_redacted_debug!(Entropy, Mnemonic, Seed);

/// Returns the compile-time embedded sorted English BIP-39 wordlist (`2048` words).
#[inline]
#[must_use]
pub fn wordlist() -> &'static [&'static str; WORD_COUNT] {
    &WORDLIST
}

/// Reports whether `entropy.len()` is a valid BIP-39 byte length (`16 | 20 | 24 | 28 | 32`).
#[inline]
#[must_use]
pub fn is_valid_entropy_len(len: usize) -> bool {
    (16..=32).contains(&len) && len.is_multiple_of(4)
}

/// Encodes `entropy` (`16 | 20 | 24 | 28 | 32` bytes) into a canonical English BIP-39 [`Mnemonic`].
pub fn entropy_to_mnemonic(entropy: &[u8]) -> Result<Mnemonic, WalletError> {
    let len = entropy.len();
    if !is_valid_entropy_len(len) {
        return Err(WalletError::Bip39(format!(
            "invalid entropy length {len} bytes: must be 16, 20, 24, 28, or 32"
        )));
    }

    let cs_bits = len / 4; // 4, 5, 6, 7, or 8 checksum bits
    let word_count = (len * 8 + cs_bits) / 11;
    let mut digest = hash_sha256_bytes(entropy);

    let mut buf = [0u8; 33];
    buf[..len].copy_from_slice(entropy);
    buf[len] = digest[0];
    digest.zeroize();

    let list = wordlist();
    let mut phrase = String::with_capacity(word_count * 9);
    let mut bit_pos = 0usize;
    for word_i in 0..word_count {
        if word_i > 0 {
            phrase.push(' ');
        }
        let mut idx = 0u16;
        for _ in 0..11 {
            let bit = (buf[bit_pos >> 3] >> (7 - (bit_pos & 7))) & 1;
            idx = (idx << 1) | u16::from(bit);
            bit_pos += 1;
        }
        phrase.push_str(list[usize::from(idx)]);
    }
    buf.zeroize();

    Ok(Mnemonic(phrase))
}

/// Parses and validates an English BIP-39 mnemonic phrase, returning both its canonical
/// single-space [`Mnemonic`] and its decoded [`Entropy`].
pub fn parse_mnemonic(phrase: &str) -> Result<(Mnemonic, Entropy), WalletError> {
    let words: Vec<&str> = phrase.split_whitespace().collect();
    if !matches!(words.len(), 12 | 15 | 18 | 21 | 24) {
        return Err(WalletError::Bip39(format!(
            "invalid mnemonic word count {}: must be 12, 15, 18, 21, or 24",
            words.len()
        )));
    }

    let list = wordlist();
    let mut buf = [0u8; 33];
    let mut bit_pos = 0usize;
    let mut canonical = String::with_capacity(words.len() * 9);

    for (word_i, word) in words.iter().enumerate() {
        let Ok(idx) = list.binary_search(word) else {
            buf.zeroize();
            canonical.zeroize();
            return Err(WalletError::Bip39(format!(
                "word {word:?} not found in English BIP-39 wordlist"
            )));
        };
        if word_i > 0 {
            canonical.push(' ');
        }
        canonical.push_str(list[idx]);

        let idx_u16 = idx as u16;
        for shift in (0..11).rev() {
            if ((idx_u16 >> shift) & 1) != 0 {
                buf[bit_pos >> 3] |= 1 << (7 - (bit_pos & 7));
            }
            bit_pos += 1;
        }
    }

    let ent_bytes = (words.len() / 3) * 4;
    let cs_bits = ent_bytes / 4;
    let shift = 8 - cs_bits;
    let mut digest = hash_sha256_bytes(&buf[..ent_bytes]);
    let expected_cs = digest[0] >> shift;
    digest.zeroize();

    let actual_cs = buf[ent_bytes] >> shift;
    if actual_cs != expected_cs {
        buf.zeroize();
        canonical.zeroize();
        return Err(WalletError::Bip39("invalid mnemonic checksum".to_string()));
    }

    let entropy = buf[..ent_bytes].to_vec();
    buf.zeroize();
    Ok((Mnemonic(canonical), Entropy(entropy)))
}

/// Decodes and validates an English BIP-39 mnemonic phrase into its raw [`Entropy`].
pub fn mnemonic_to_entropy(phrase: &str) -> Result<Entropy, WalletError> {
    parse_mnemonic(phrase).map(|(_, entropy)| entropy)
}

/// Reports whether `phrase` is a valid English BIP-39 mnemonic (word count, wordlist, checksum).
#[must_use]
pub fn is_valid_mnemonic(phrase: &str) -> bool {
    parse_mnemonic(phrase).is_ok()
}

/// Derives the 64-byte BIP-39 [`Seed`] from an already-canonical [`Mnemonic`] and `passphrase`
/// using 2,048-iteration PBKDF2-HMAC-SHA512 (`salt = "mnemonic" + passphrase`).
pub fn canonical_mnemonic_to_seed(mnemonic: &Mnemonic, passphrase: &str) -> Seed {
    let mut salt = Vec::with_capacity(8 + passphrase.len());
    salt.extend_from_slice(b"mnemonic");
    salt.extend_from_slice(passphrase.as_bytes());

    let seed = pbkdf2_hmac_sha512_64(mnemonic.as_str().as_bytes(), &salt);
    salt.zeroize();
    seed
}

/// Validates an English BIP-39 mnemonic phrase and derives its 64-byte PBKDF2-HMAC-SHA512 [`Seed`].
pub fn mnemonic_to_seed(phrase: &str, passphrase: &str) -> Result<Seed, WalletError> {
    let (canonical, _entropy) = parse_mnemonic(phrase)?;
    Ok(canonical_mnemonic_to_seed(&canonical, passphrase))
}

/// Single-block (`dkLen = 64 == hLen`) PBKDF2-HMAC-SHA512 with 2,048 iterations (RFC 2898 / BIP-39).
fn pbkdf2_hmac_sha512_64(password: &[u8], salt: &[u8]) -> Seed {
    let base_mac =
        HmacSha512::new_from_slice(password).expect("HMAC-SHA512 accepts any key length");

    let mut mac = base_mac.clone();
    mac.update(salt);
    mac.update(&1u32.to_be_bytes());
    let mut u = [0u8; 64];
    let mut t = [0u8; 64];
    u.copy_from_slice(&mac.finalize().into_bytes());
    t.copy_from_slice(&u);

    for _ in 1..PBKDF2_ITERATIONS {
        let mut iter_mac = base_mac.clone();
        iter_mac.update(&u);
        u.copy_from_slice(&iter_mac.finalize().into_bytes());
        for (tb, ub) in t.iter_mut().zip(u.iter()) {
            *tb ^= *ub;
        }
    }

    u.zeroize();
    Seed(t)
}
