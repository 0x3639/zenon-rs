//! Cryptographic hash, signature, curve, and Base64 primitives shared across `zenon-rs`.
//!
//! 1:1 port of Go `common/crypto/hash.go` plus the cross-crate crypto parity helpers specified
//! in `PORTING.md` §3 (FIPS-202 SHA3-256 vs legacy Keccak-256, SHA-256, RIPEMD-160, Blake2b,
//! Ed25519 / Edwards25519 PTLC checks, secp256k1 decompression/recovery/scalar-base-mult,
//! BIP-340 Schnorr `verify_raw`, and Go-compatible newline-stripping Base64).

use base64::alphabet;
use base64::engine::general_purpose::{
    GeneralPurpose, GeneralPurposeConfig, STANDARD as BASE64_STANDARD,
};
use base64::engine::DecodePaddingMode;
use base64::Engine as _;
use blake2::digest::consts::U32;
use blake2::{Blake2b, Blake2b512};
use curve25519_dalek::edwards::CompressedEdwardsY;
use curve25519_dalek::traits::IsIdentity;
use ed25519_dalek::{Signature as Ed25519Signature, Signer, SigningKey, Verifier, VerifyingKey};
use k256::ecdsa::{RecoveryId, Signature as SecpSignature, VerifyingKey as SecpVerifyingKey};
use k256::elliptic_curve::sec1::{FromEncodedPoint, ToEncodedPoint};
use k256::elliptic_curve::PrimeField;
use k256::schnorr::{Signature as SchnorrSignature, VerifyingKey as SchnorrVerifyingKey};
use k256::{AffinePoint, EncodedPoint, ProjectivePoint, Scalar};
use ripemd::Ripemd160;
use sha2::{Digest as _, Sha256};
use sha3::{Keccak256, Sha3_256};

/// Errors returned by cryptographic helper operations.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CryptoError {
    #[error("invalid public key length: expected {expected}, got {got}")]
    InvalidPublicKeyLength { expected: usize, got: usize },
    #[error("invalid signature length: expected {expected}, got {got}")]
    InvalidSignatureLength { expected: usize, got: usize },
    #[error("invalid message length: expected {expected}, got {got}")]
    InvalidMessageLength { expected: usize, got: usize },
    #[error("invalid scalar length: expected {expected}, got {got}")]
    InvalidScalarLength { expected: usize, got: usize },
    #[error("invalid edwards25519 point")]
    InvalidEd25519Point,
    #[error("small-order edwards25519 point")]
    SmallOrderEd25519Point,
    #[error("invalid compressed secp256k1 public key")]
    InvalidCompressedSecp256k1PubKey,
    #[error("invalid secp256k1 scalar")]
    InvalidSecp256k1Scalar,
    #[error("secp256k1 scalar does not match point")]
    Secp256k1ScalarMismatch,
    #[error("invalid secp256k1 recovery id: {0}")]
    InvalidRecoveryId(u8),
    #[error("secp256k1 signature recovery failed")]
    Secp256k1RecoveryFailed,
    #[error("invalid BIP-340 public key")]
    InvalidBip340PubKey,
    #[error("invalid BIP-340 signature")]
    InvalidBip340Signature,
    #[error("invalid base64: {0}")]
    InvalidBase64(String),
}

/// Returns the **FIPS-202 SHA3-256** digest of the plain concatenation of `data`.
///
/// This is the canonical protocol hash of Zenon (`common/crypto.Hash`).
/// **NOT** interchangeable with [`keccak256`].
pub fn hash(data: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha3_256::new();
    for item in data {
        hasher.update(item);
    }
    hasher.finalize().into()
}

/// Convenience single-slice FIPS-202 SHA3-256 digest.
#[inline]
pub fn hash_bytes(data: &[u8]) -> [u8; 32] {
    Sha3_256::digest(data).into()
}

/// Returns the **SHA-256** digest of the plain concatenation of `data` (`common/crypto.HashSHA256`).
pub fn hash_sha256(data: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for item in data {
        hasher.update(item);
    }
    hasher.finalize().into()
}

/// Convenience single-slice SHA-256 digest.
#[inline]
pub fn hash_sha256_bytes(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Returns the **legacy (pre-FIPS-202) Keccak-256** digest of the plain concatenation of `data`
/// (`common/crypto.Keccak256`).
///
/// Used by Ethereum/devp2p discovery, RLPx handshake secrets, and EVM Bridge messages.
/// **NOT** interchangeable with [`hash`].
pub fn keccak256(data: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Keccak256::new();
    for item in data {
        hasher.update(item);
    }
    hasher.finalize().into()
}

/// Convenience single-slice legacy Keccak-256 digest.
#[inline]
pub fn keccak256_bytes(data: &[u8]) -> [u8; 32] {
    Keccak256::digest(data).into()
}

/// Returns the **RIPEMD-160** digest of the plain concatenation of `data`.
pub fn ripemd160(data: &[&[u8]]) -> [u8; 20] {
    let mut hasher = Ripemd160::new();
    for item in data {
        hasher.update(item);
    }
    hasher.finalize().into()
}

/// Bitcoin-style `HASH160(data) = RIPEMD160(SHA256(data))`, used by Swap verification.
pub fn hash160(data: &[u8]) -> [u8; 20] {
    let sha = hash_sha256_bytes(data);
    ripemd160(&[&sha])
}

/// Returns the **Blake2b-512** digest of the plain concatenation of `data`.
pub fn blake2b_512(data: &[&[u8]]) -> [u8; 64] {
    let mut hasher = Blake2b512::new();
    for item in data {
        hasher.update(item);
    }
    hasher.finalize().into()
}

/// Returns the **Blake2b-256** digest of the plain concatenation of `data`.
pub fn blake2b_256(data: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Blake2b::<U32>::new();
    for item in data {
        hasher.update(item);
    }
    hasher.finalize().into()
}

/// Derives the 32-byte Ed25519 public key from a 32-byte seed.
pub fn ed25519_public_key(seed: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(seed).verifying_key().to_bytes()
}

/// Signs `message` with a 32-byte Ed25519 seed, returning the 64-byte RFC 8032 signature.
pub fn ed25519_sign(seed: &[u8; 32], message: &[u8]) -> [u8; 64] {
    SigningKey::from_bytes(seed).sign(message).to_bytes()
}

/// Verifies an Ed25519 signature using cofactorless RFC 8032 verification with ZIP-215
/// point decoding (`VerifyingKey::verify`), matching Go's `crypto/ed25519.Verify`.
///
/// NOTE (`PORTING.md` §3): Does NOT use `verify_strict`, preserving Go's acceptance of
/// non-canonical `y` encodings in historical/ZIP-215 points.
pub fn ed25519_verify(pub_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let Ok(pk_bytes): Result<[u8; 32], _> = pub_key.try_into() else {
        return false;
    };
    let Ok(sig_bytes): Result<[u8; 64], _> = signature.try_into() else {
        return false;
    };
    let Ok(vk) = VerifyingKey::from_bytes(&pk_bytes) else {
        return false;
    };
    let sig = Ed25519Signature::from_bytes(&sig_bytes);
    vk.verify(message, &sig).is_ok()
}

/// Validates a 32-byte Ed25519 PTLC point-lock (`vm/embedded/implementation/ptlc.go:56-65`):
/// decompresses via ZIP-215 `CompressedEdwardsY::decompress()` (matching
/// `filippo.io/edwards25519.Point.SetBytes`) and rejects small-order points via
/// `point.mul_by_cofactor().is_identity()`.
pub fn check_ed25519_point_lock(point_lock: &[u8]) -> Result<(), CryptoError> {
    let Ok(arr): Result<[u8; 32], _> = point_lock.try_into() else {
        return Err(CryptoError::InvalidPublicKeyLength {
            expected: 32,
            got: point_lock.len(),
        });
    };
    let Some(point) = CompressedEdwardsY(arr).decompress() else {
        return Err(CryptoError::InvalidEd25519Point);
    };
    if point.mul_by_cofactor().is_identity() {
        return Err(CryptoError::SmallOrderEd25519Point);
    }
    Ok(())
}

/// Decompresses a 33-byte SEC1 compressed secp256k1 public key (`0x02`/`0x03` prefix)
/// into its canonical 65-byte uncompressed form `[0x04 || X(32B BE) || Y(32B BE)]`.
///
/// Rejects wrong length, non-`0x02`/`0x03` prefix, and off-curve coordinates.
pub fn secp256k1_decompress_pubkey(compressed: &[u8]) -> Result<[u8; 65], CryptoError> {
    if compressed.len() != 33 {
        return Err(CryptoError::InvalidPublicKeyLength {
            expected: 33,
            got: compressed.len(),
        });
    }
    if compressed[0] != 0x02 && compressed[0] != 0x03 {
        return Err(CryptoError::InvalidCompressedSecp256k1PubKey);
    }
    let encoded = EncodedPoint::from_bytes(compressed)
        .map_err(|_| CryptoError::InvalidCompressedSecp256k1PubKey)?;
    let point_ct = AffinePoint::from_encoded_point(&encoded);
    if bool::from(point_ct.is_none()) {
        return Err(CryptoError::InvalidCompressedSecp256k1PubKey);
    }
    let point = point_ct.unwrap();
    let uncompressed = point.to_encoded_point(false);
    let bytes = uncompressed.as_bytes();
    if bytes.len() != 65 {
        return Err(CryptoError::InvalidCompressedSecp256k1PubKey);
    }
    let mut out = [0u8; 65];
    out.copy_from_slice(bytes);
    Ok(out)
}

/// Decompresses a 33-byte compressed secp256k1 public key into Go's pre-`DynamicPlasmaSpork`
/// unpadded coordinate encoding `[0x04 || minimal_BE(X) || minimal_BE(Y)]` (PR #347 / `PORTING.md` §6.3).
///
/// Leading zero bytes are stripped from `X` and `Y` independently, matching Go's
/// `append(append([]byte{0x04}, X.Bytes()...), Y.Bytes()...)`.
pub fn secp256k1_decompress_pubkey_minimal_coords(
    compressed: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let full = secp256k1_decompress_pubkey(compressed)?;
    let x = strip_leading_zeros(&full[1..33]);
    let y = strip_leading_zeros(&full[33..65]);
    let mut out = Vec::with_capacity(1 + x.len() + y.len());
    out.push(0x04);
    out.extend_from_slice(x);
    out.extend_from_slice(y);
    Ok(out)
}

fn strip_leading_zeros(slice: &[u8]) -> &[u8] {
    let first_non_zero = slice.iter().position(|&b| b != 0).unwrap_or(slice.len());
    &slice[first_non_zero..]
}

/// Verifies a secp256k1 PTLC scalar witness (`k * G == compressed_point`), matching
/// `vm/embedded/implementation/ptlc.go:82-97`.
///
/// Rejects `scalar == 0` or `scalar >= N` (no modular reduction).
pub fn secp256k1_verify_point_scalar(
    compressed_point: &[u8],
    scalar_bytes: &[u8],
) -> Result<(), CryptoError> {
    if compressed_point.len() != 33 {
        return Err(CryptoError::InvalidPublicKeyLength {
            expected: 33,
            got: compressed_point.len(),
        });
    }
    let Ok(scalar_arr): Result<[u8; 32], _> = scalar_bytes.try_into() else {
        return Err(CryptoError::InvalidScalarLength {
            expected: 32,
            got: scalar_bytes.len(),
        });
    };
    let repr = k256::FieldBytes::from(scalar_arr);
    let scalar_ct = Scalar::from_repr(repr);
    if bool::from(scalar_ct.is_none()) {
        return Err(CryptoError::InvalidSecp256k1Scalar);
    }
    let scalar = scalar_ct.unwrap();
    if bool::from(scalar.is_zero()) {
        return Err(CryptoError::InvalidSecp256k1Scalar);
    }
    let derived = (ProjectivePoint::GENERATOR * scalar).to_affine();
    let encoded = derived.to_encoded_point(true);
    if encoded.as_bytes() != compressed_point {
        return Err(CryptoError::Secp256k1ScalarMismatch);
    }
    Ok(())
}

/// Recovers the 65-byte uncompressed secp256k1 public key `[0x04 || X(32B) || Y(32B)]`
/// from a 32-byte digest and a 65-byte `[R(32) || S(32) || V(1)]` recoverable signature.
///
/// Matches Go's `github.com/ethereum/go-ethereum/crypto/secp256k1.RecoverPubkey`:
/// accepts **both low-S and high-S** signatures and `V in 0..=3` (`PORTING.md` §3).
pub fn secp256k1_recover_pubkey(msg_hash: &[u8], sig_65: &[u8]) -> Result<[u8; 65], CryptoError> {
    if msg_hash.len() != 32 {
        return Err(CryptoError::InvalidMessageLength {
            expected: 32,
            got: msg_hash.len(),
        });
    }
    if sig_65.len() != 65 {
        return Err(CryptoError::InvalidSignatureLength {
            expected: 65,
            got: sig_65.len(),
        });
    }
    let v = sig_65[64];
    if v > 3 {
        return Err(CryptoError::InvalidRecoveryId(v));
    }
    let recid = RecoveryId::from_byte(v).ok_or(CryptoError::InvalidRecoveryId(v))?;
    let sig = SecpSignature::from_slice(&sig_65[..64])
        .map_err(|_| CryptoError::Secp256k1RecoveryFailed)?;

    // k256's `VerifyingKey::recover_from_prehash` invokes `verify_prehash`, which rejects
    // high-S signatures. For any high-S signature `(r, s, v)`, `(r, N - s, v ^ 1)` has the
    // exact same curve-membership validity and recovers the exact same public key because
    // `(-s)*(-R) == s*R` and `p` is odd (so `-R` always flips Y parity and keeps X identical).
    let (norm_sig, norm_recid) = match sig.normalize_s() {
        Some(low_s) => (
            low_s,
            RecoveryId::new(!recid.is_y_odd(), recid.is_x_reduced()),
        ),
        None => (sig, recid),
    };

    let vk = SecpVerifyingKey::recover_from_prehash(msg_hash, &norm_sig, norm_recid)
        .map_err(|_| CryptoError::Secp256k1RecoveryFailed)?;
    let encoded = vk.to_encoded_point(false);
    let bytes = encoded.as_bytes();
    if bytes.len() != 65 {
        return Err(CryptoError::Secp256k1RecoveryFailed);
    }
    let mut out = [0u8; 65];
    out.copy_from_slice(bytes);
    Ok(out)
}

/// Parses a 32-byte x-only BIP-340 Schnorr public key (`btcec/v2/schnorr.ParsePubKey`).
pub fn bip340_parse_pubkey(x_only_32: &[u8]) -> Result<SchnorrVerifyingKey, CryptoError> {
    if x_only_32.len() != 32 {
        return Err(CryptoError::InvalidPublicKeyLength {
            expected: 32,
            got: x_only_32.len(),
        });
    }
    SchnorrVerifyingKey::from_bytes(x_only_32).map_err(|_| CryptoError::InvalidBip340PubKey)
}

/// Go `encoding/base64.StdEncoding` decoder configuration: canonical padding required,
/// non-zero trailing pad bits ignored (matching Go `base64.StdEncoding`, which does NOT
/// enforce `Strict()`).
const BASE64_GO_STD: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireCanonical),
);

/// Verifies a 64-byte BIP-340 Schnorr signature over a **raw 32-byte message digest**
/// without double-hashing (`VerifyingKey::verify_raw`), matching `btcec/v2/schnorr`
/// (`PORTING.md` §3).
pub fn bip340_verify_raw(
    msg_32: &[u8],
    pub_key_32: &[u8],
    sig_64: &[u8],
) -> Result<(), CryptoError> {
    if msg_32.len() != 32 {
        return Err(CryptoError::InvalidMessageLength {
            expected: 32,
            got: msg_32.len(),
        });
    }
    if sig_64.len() != 64 {
        return Err(CryptoError::InvalidSignatureLength {
            expected: 64,
            got: sig_64.len(),
        });
    }
    let sig =
        SchnorrSignature::try_from(sig_64).map_err(|_| CryptoError::InvalidBip340Signature)?;
    let vk = bip340_parse_pubkey(pub_key_32)?;
    vk.verify_raw(msg_32, &sig)
        .map_err(|_| CryptoError::InvalidBip340Signature)
}

/// Decodes standard Base64 while silently ignoring `\r` and `\n` and allowing non-zero
/// trailing pad bits (requiring canonical padding), matching Go's
/// `encoding/base64.StdEncoding.DecodeString` (`PORTING.md` §3).
pub fn decode_base64_go_std(s: &str) -> Result<Vec<u8>, CryptoError> {
    if s.as_bytes().iter().any(|&b| b == b'\r' || b == b'\n') {
        let cleaned: Vec<u8> = s.bytes().filter(|&b| b != b'\r' && b != b'\n').collect();
        BASE64_GO_STD
            .decode(cleaned)
            .map_err(|e| CryptoError::InvalidBase64(e.to_string()))
    } else {
        BASE64_GO_STD
            .decode(s)
            .map_err(|e| CryptoError::InvalidBase64(e.to_string()))
    }
}

/// Encodes `data` as standard padded Base64 (`encoding/base64.StdEncoding.EncodeToString`).
pub fn encode_base64_std(data: &[u8]) -> String {
    BASE64_STANDARD.encode(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::expect_bytes;
    use k256::ecdsa::SigningKey as SecpSigningKey;
    use k256::schnorr::SigningKey as SchnorrSigningKey;

    #[test]
    fn test_empty_hash() {
        let h = hash(&[]);
        expect_bytes(
            &h,
            "0xa7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a",
        );
    }

    #[test]
    fn test_empty_hash_sha256() {
        let h = hash_sha256(&[]);
        expect_bytes(
            &h,
            "0xe3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        );
    }

    #[test]
    fn test_empty_keccak256_differs_from_sha3() {
        let k = keccak256(&[]);
        expect_bytes(
            &k,
            "0xc5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470",
        );
        assert_ne!(k, hash(&[]));
    }

    #[test]
    fn test_ed25519_sign_verify_and_ptlc_point_lock() {
        let seed = [0x42u8; 32];
        let pk = ed25519_public_key(&seed);
        let msg = b"zenon network of momentum";
        let sig = ed25519_sign(&seed, msg);
        assert!(ed25519_verify(&pk, msg, &sig));
        assert!(!ed25519_verify(&pk, b"wrong", &sig));
        assert!(check_ed25519_point_lock(&pk).is_ok());

        // Identity point (order 1, small-order) MUST be rejected by check_ed25519_point_lock
        let mut identity = [0u8; 32];
        identity[0] = 1; // y = 1, sign = 0 is the Edwards25519 identity point
        assert_eq!(
            check_ed25519_point_lock(&identity),
            Err(CryptoError::SmallOrderEd25519Point)
        );
    }

    #[test]
    fn test_secp256k1_decompress_scalar_and_high_s_recovery() {
        let mut secret = [0u8; 32];
        secret[31] = 7;
        let sk = SecpSigningKey::from_bytes((&secret).into()).unwrap();
        let vk = sk.verifying_key();
        let compressed = vk.to_encoded_point(true);
        let uncompressed = vk.to_encoded_point(false);

        let dec = secp256k1_decompress_pubkey(compressed.as_bytes()).unwrap();
        assert_eq!(&dec[..], uncompressed.as_bytes());

        // Scalar verification
        assert!(secp256k1_verify_point_scalar(compressed.as_bytes(), &secret).is_ok());
        assert!(secp256k1_verify_point_scalar(compressed.as_bytes(), &[0u8; 32]).is_err());
        assert!(secp256k1_verify_point_scalar(compressed.as_bytes(), &[0xffu8; 32]).is_err());

        // Recover with low-S
        let digest = keccak256_bytes(b"bridge message");
        let (sig, recid) = sk.sign_prehash_recoverable(&digest).unwrap();
        let mut sig65 = [0u8; 65];
        sig65[..64].copy_from_slice(&sig.to_bytes());
        sig65[64] = recid.to_byte();
        let rec_low = secp256k1_recover_pubkey(&digest, &sig65).unwrap();
        assert_eq!(rec_low, dec);

        // Flip to high-S (s' = N - s, v' = v ^ 1): Go secp256k1.RecoverPubkey MUST accept it!
        let (r_scalar, s_scalar) = sig.split_scalars();
        let neg_s = -(*s_scalar);
        let mut high_sig65 = [0u8; 65];
        high_sig65[..32].copy_from_slice(&r_scalar.to_bytes());
        high_sig65[32..64].copy_from_slice(&neg_s.to_bytes());
        high_sig65[64] = recid.to_byte() ^ 1;
        let rec_high = secp256k1_recover_pubkey(&digest, &high_sig65).unwrap();
        assert_eq!(rec_high, dec);
    }

    #[test]
    fn test_bip340_verify_raw() {
        let mut secret = [0u8; 32];
        secret[31] = 11;
        let sk = SchnorrSigningKey::from_bytes(&secret).unwrap();
        let pk_bytes = sk.verifying_key().to_bytes();
        let msg32 = hash_bytes(b"ptlc message");
        let aux = [0u8; 32];
        let sig = sk.sign_raw(&msg32, &aux).unwrap();

        assert!(bip340_verify_raw(&msg32, &pk_bytes, &sig.to_bytes()).is_ok());
        assert!(bip340_verify_raw(b"too short", &pk_bytes, &sig.to_bytes()).is_err());

        // M1 regression: malformed signature lengths (< 32, 63, 65) must return
        // InvalidSignatureLength without panicking inside k256::schnorr::Signature::try_from.
        for bad_len in [0usize, 16, 31, 63, 65] {
            let bad_sig = vec![0xABu8; bad_len];
            assert_eq!(
                bip340_verify_raw(&msg32, &pk_bytes, &bad_sig),
                Err(CryptoError::InvalidSignatureLength {
                    expected: 64,
                    got: bad_len,
                })
            );
        }
    }

    #[test]
    fn test_go_base64_parity() {
        let raw = b"hello zenon bridge";
        let b64 = encode_base64_std(raw);
        let with_crlf = format!("{}\r\n{}", &b64[..8], &b64[8..]);
        assert_eq!(decode_base64_go_std(&with_crlf).unwrap(), raw);

        // C1: Non-zero trailing pad bits MUST be accepted (matching Go base64.StdEncoding).
        assert_eq!(decode_base64_go_std("QUI=").unwrap(), b"AB");
        assert_eq!(decode_base64_go_std("QUJ=").unwrap(), b"AB"); // non-zero 2 trailing bits
        assert_eq!(decode_base64_go_std("QQ==").unwrap(), b"A");
        assert_eq!(decode_base64_go_std("QR==").unwrap(), b"A"); // non-zero 4 trailing bits

        // 64-byte signature (64 % 3 == 1 -> "=="): 4 unused trailing bits in char 85.
        let sig64 = [0x5Au8; 64];
        let canonical64 = encode_base64_std(&sig64);
        assert_eq!(canonical64.len(), 88);
        assert!(canonical64.ends_with("=="));
        let mut non_canonical64 = canonical64.into_bytes();
        // Last byte 0x5A = 0b0101_1010 -> char 85 is 0b10_0000 ('g'); set all 4 pad bits -> 0b10_1111 ('v').
        assert_eq!(non_canonical64[85], b'g');
        non_canonical64[85] = b'v';
        assert_eq!(
            decode_base64_go_std(&String::from_utf8(non_canonical64).unwrap()).unwrap(),
            sig64
        );

        // 65-byte ECDSA signature (65 % 3 == 2 -> "="): 2 unused trailing bits in char 86.
        let sig65 = [0x5Au8; 65];
        let canonical65 = encode_base64_std(&sig65);
        assert_eq!(canonical65.len(), 88);
        assert!(canonical65.ends_with('=') && !canonical65.ends_with("=="));
        let mut non_canonical65 = canonical65.into_bytes();
        // Last two bytes 0x5A 0x5A -> char 86 is 0b1010_00 ('o'); set both pad bits -> 0b1010_11 ('r').
        assert_eq!(non_canonical65[86], b'o');
        non_canonical65[86] = b'r';
        assert_eq!(
            decode_base64_go_std(&String::from_utf8(non_canonical65).unwrap()).unwrap(),
            sig65
        );

        // Newline placements anywhere in payload / padding / trailing.
        assert_eq!(decode_base64_go_std("QU\nI=").unwrap(), b"AB");
        assert_eq!(decode_base64_go_std("QUI\n=").unwrap(), b"AB");
        assert_eq!(decode_base64_go_std("QUI=\n").unwrap(), b"AB");
        assert_eq!(decode_base64_go_std("\r\nQ\r\nU\nJ\r=\n").unwrap(), b"AB");

        // Missing padding must be rejected.
        assert!(decode_base64_go_std("QUI").is_err());
        assert!(decode_base64_go_std("QQ").is_err());

        // Extra / invalid padding must be rejected.
        assert!(decode_base64_go_std("QUI==").is_err());
        assert!(decode_base64_go_std("QQ===").is_err());
        assert!(decode_base64_go_std("====").is_err());
        assert!(decode_base64_go_std("Q===").is_err());

        // Trailing garbage after padding must be rejected.
        assert!(decode_base64_go_std("QUI=A").is_err());
        assert!(decode_base64_go_std("QQ==!").is_err());
        assert!(decode_base64_go_std("QUI= ").is_err());
    }
}
