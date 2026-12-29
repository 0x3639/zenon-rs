//! Cryptographic hash, CSPRNG, signature, curve, and Base64 primitives shared across `zenon-rs`.
//!
//! Accepted ADR `D3 = C-A`: retains hardware-accelerated RustCrypto primitives (`sha3 [asm]`,
//! `sha2`, `hmac`, `ed25519-dalek` [cofactorless RFC 8032], `curve25519-dalek`, `k256`,
//! `zeroize`, `getrandom`) while replacing `ripemd`, `blake2`, and `base64` with pure-Rust
//! `#![forbid(unsafe_code)]` implementations.

#![forbid(unsafe_code)]

pub mod blake2b;
pub mod ripemd160;

use curve25519_dalek::edwards::CompressedEdwardsY;
use curve25519_dalek::traits::IsIdentity;
use ed25519_dalek::{Signature as Ed25519Signature, Signer, SigningKey, Verifier, VerifyingKey};
use k256::ecdsa::{
    RecoveryId, Signature as SecpSignature, SigningKey as SecpSigningKey,
    VerifyingKey as SecpVerifyingKey,
};
use k256::elliptic_curve::group::prime::PrimeCurveAffine;
use k256::elliptic_curve::ops::{LinearCombination, Reduce};
use k256::elliptic_curve::point::AffineCoordinates;
use k256::elliptic_curve::sec1::{FromEncodedPoint, ToEncodedPoint};
use k256::elliptic_curve::PrimeField;
use k256::schnorr::{SigningKey as SchnorrSigningKey, VerifyingKey as SchnorrVerifyingKey};
use k256::{AffinePoint, EncodedPoint, FieldBytes, ProjectivePoint, Scalar, U256};
use sha2::{Digest as _, Sha256};
use sha3::{Keccak256, Sha3_256};

use crate::define_error;
use crate::encoding::base64;
use crate::types::{Address, ADDRESS_CORE_SIZE, ADDRESS_SIZE, USER_ADDR_BYTE};

pub use self::blake2b::{blake2b_256, blake2b_512, blake2b_var, Blake2b};
pub use self::ripemd160::{ripemd160, Ripemd160};

define_error! {
    /// Errors returned by cryptographic helper operations.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum CryptoError {
        InvalidPublicKeyLength { expected: usize, got: usize } =>
            "invalid public key length: expected {expected}, got {got}",
        InvalidSignatureLength { expected: usize, got: usize } =>
            "invalid signature length: expected {expected}, got {got}",
        InvalidMessageLength { expected: usize, got: usize } =>
            "invalid message length: expected {expected}, got {got}",
        InvalidScalarLength { expected: usize, got: usize } =>
            "invalid scalar length: expected {expected}, got {got}",
        InvalidEd25519Point => "invalid edwards25519 point",
        SmallOrderEd25519Point => "small-order edwards25519 point",
        InvalidCompressedSecp256k1PubKey => "invalid compressed secp256k1 public key",
        InvalidSecp256k1Scalar => "invalid secp256k1 scalar",
        Secp256k1ScalarMismatch => "secp256k1 scalar does not match point",
        InvalidRecoveryId(v: u8) => "invalid secp256k1 recovery id: {v}",
        Secp256k1RecoveryFailed => "secp256k1 signature recovery failed",
        InvalidBip340PubKey => "invalid BIP-340 public key",
        InvalidBip340Signature => "invalid BIP-340 signature",
        InvalidBase64(msg: String) => "invalid base64: {msg}",
        CsprngFailure(msg: String) => "OS CSPRNG failure: {msg}",
    }
}

/// Fills `dest` with cryptographically secure random bytes from the OS CSPRNG (`getrandom`).
pub fn fill_random_bytes(dest: &mut [u8]) -> Result<(), CryptoError> {
    getrandom::fill(dest).map_err(|e| CryptoError::CsprngFailure(e.to_string()))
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

/// Convenience single-slice FIPS-202 SHA3-256 digest (`sha3_256`).
#[inline]
pub fn hash_bytes(data: &[u8]) -> [u8; 32] {
    Sha3_256::digest(data).into()
}

/// Alias for [`hash_bytes`] making FIPS-202 SHA3-256 domain separation explicit.
#[inline]
pub fn sha3_256(data: &[u8]) -> [u8; 32] {
    hash_bytes(data)
}

/// Zero-allocation streaming FIPS-202 SHA3-256 hasher backed by hardware-accelerated `sha3`.
#[derive(Clone)]
pub struct Sha3Stream(Sha3_256);

impl Default for Sha3Stream {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Sha3Stream {
    /// Creates a fresh streaming FIPS-202 SHA3-256 state.
    #[inline]
    #[must_use]
    pub fn new() -> Self {
        Self(Sha3_256::new())
    }

    /// Absorbs `data` into the sponge state.
    #[inline]
    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    /// Finalizes the stream and returns the 32-byte FIPS-202 SHA3-256 digest.
    #[inline]
    #[must_use]
    pub fn finalize(self) -> [u8; 32] {
        self.0.finalize().into()
    }

    /// Finalizes the stream and returns a [`crate::types::Hash`].
    #[inline]
    #[must_use]
    pub fn finalize_hash(self) -> crate::types::Hash {
        crate::types::Hash(self.finalize())
    }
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
/// **NOT** interchangeable with [`hash`] / [`sha3_256`].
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

/// Bitcoin-style `HASH160(data) = RIPEMD160(SHA256(data))`, used by Swap & Legacy Pillar.
pub fn hash160(data: &[u8]) -> [u8; 20] {
    let sha = hash_sha256_bytes(data);
    ripemd160(&[&sha])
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
/// NOTE (`PORTING.md` §3, T3, PR #350):
/// - NEVER uses `verify_strict` (preserves Go's acceptance of non-canonical `y` encodings in `A`
///   while rejecting non-canonical `R` and `S >= L`).
/// - Returns `false` cleanly without panicking if `pub_key.len() != 32` or `signature.len() != 64`.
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

/// Alias for [`ed25519_verify`] matching v2 naming (`crypto::verify_ed25519`).
#[inline]
pub fn verify_ed25519(pub_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    ed25519_verify(pub_key, message, signature)
}

/// Derives the user [`Address`] from an Ed25519 public key:
/// `[0x00] || SHA3_256(pub_key)[0..19]` (`types.PubKeyToAddress`).
pub fn ed25519_pubkey_to_address(pub_key: &[u8]) -> Address {
    let digest = hash_bytes(pub_key);
    let mut raw = [0u8; ADDRESS_SIZE];
    raw[0] = USER_ADDR_BYTE;
    raw[1..].copy_from_slice(&digest[..ADDRESS_CORE_SIZE]);
    Address(raw)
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
/// unpadded coordinate encoding `[0x04 || minimal_BE(X) || minimal_BE(Y)]` (PR #347).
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

/// Verifies a secp256k1 PTLC scalar witness (`k * G == compressed_point`), rejecting
/// `scalar == 0` or `scalar >= N` (no modular reduction).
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
/// Matches Go's `go-ethereum/crypto/secp256k1.RecoverPubkey` (T1):
/// accepts **both low-S and high-S** signatures and `V in 0..=3`.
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

/// Derives the 65-byte uncompressed secp256k1 public key `[0x04 || X(32B BE) || Y(32B BE)]`
/// from a 32-byte big-endian private scalar.
pub fn secp256k1_pubkey_uncompressed(prv: &[u8]) -> Result<[u8; 65], CryptoError> {
    if prv.len() != 32 {
        return Err(CryptoError::InvalidScalarLength {
            expected: 32,
            got: prv.len(),
        });
    }
    let sk = SecpSigningKey::from_slice(prv).map_err(|_| CryptoError::InvalidSecp256k1Scalar)?;
    let encoded = sk.verifying_key().to_encoded_point(false);
    let bytes = encoded.as_bytes();
    if bytes.len() != 65 {
        return Err(CryptoError::InvalidSecp256k1Scalar);
    }
    let mut out = [0u8; 65];
    out.copy_from_slice(bytes);
    Ok(out)
}

/// Derives the 33-byte SEC1 compressed secp256k1 public key `[0x02/0x03 || X(32B BE)]`
/// from a 32-byte big-endian private scalar.
pub fn secp256k1_pubkey_compressed(prv: &[u8]) -> Result<[u8; 33], CryptoError> {
    if prv.len() != 32 {
        return Err(CryptoError::InvalidScalarLength {
            expected: 32,
            got: prv.len(),
        });
    }
    let sk = SecpSigningKey::from_slice(prv).map_err(|_| CryptoError::InvalidSecp256k1Scalar)?;
    let encoded = sk.verifying_key().to_encoded_point(true);
    let bytes = encoded.as_bytes();
    if bytes.len() != 33 {
        return Err(CryptoError::InvalidSecp256k1Scalar);
    }
    let mut out = [0u8; 33];
    out.copy_from_slice(bytes);
    Ok(out)
}

/// Signs a 32-byte prehashed digest with a 32-byte secp256k1 private scalar, returning the
/// canonical low-S 65-byte recoverable signature `[R(32) || S(32) || V(1)]` (`V in 0..=3`),
/// matching Go/Ethereum/`k256` format consumed by [`secp256k1_recover_pubkey`].
pub fn secp256k1_sign_prehash_recoverable(
    prv: &[u8],
    msg_hash: &[u8],
) -> Result<[u8; 65], CryptoError> {
    if prv.len() != 32 {
        return Err(CryptoError::InvalidScalarLength {
            expected: 32,
            got: prv.len(),
        });
    }
    if msg_hash.len() != 32 {
        return Err(CryptoError::InvalidMessageLength {
            expected: 32,
            got: msg_hash.len(),
        });
    }
    let sk = SecpSigningKey::from_slice(prv).map_err(|_| CryptoError::InvalidSecp256k1Scalar)?;
    let (sig, recid) = sk
        .sign_prehash_recoverable(msg_hash)
        .map_err(|_| CryptoError::InvalidSecp256k1Scalar)?;
    let mut out = [0u8; 65];
    out[..64].copy_from_slice(&sig.to_bytes());
    out[64] = recid.to_byte();
    Ok(out)
}

/// Derives the 32-byte x-only BIP-340 Schnorr public key from a 32-byte private scalar.
pub fn bip340_pubkey(prv: &[u8]) -> Result<[u8; 32], CryptoError> {
    if prv.len() != 32 {
        return Err(CryptoError::InvalidScalarLength {
            expected: 32,
            got: prv.len(),
        });
    }
    let sk = SchnorrSigningKey::from_bytes(prv).map_err(|_| CryptoError::InvalidSecp256k1Scalar)?;
    Ok(sk.verifying_key().to_bytes().into())
}

/// Signs a raw 32-byte message digest with a 32-byte BIP-340 Schnorr private scalar and explicit
/// 32-byte auxiliary randomness `aux_32`, without double-hashing (round-trips with
/// [`bip340_verify_raw`]).
pub fn bip340_sign_raw_with_aux(
    prv: &[u8],
    msg_32: &[u8],
    aux_32: &[u8; 32],
) -> Result<[u8; 64], CryptoError> {
    if prv.len() != 32 {
        return Err(CryptoError::InvalidScalarLength {
            expected: 32,
            got: prv.len(),
        });
    }
    if msg_32.len() != 32 {
        return Err(CryptoError::InvalidMessageLength {
            expected: 32,
            got: msg_32.len(),
        });
    }
    let sk = SchnorrSigningKey::from_bytes(prv).map_err(|_| CryptoError::InvalidSecp256k1Scalar)?;
    let sig = sk
        .sign_raw(msg_32, aux_32)
        .map_err(|_| CryptoError::InvalidBip340Signature)?;
    Ok(sig.to_bytes())
}

/// Deterministically signs a raw 32-byte prehashed digest with a 32-byte BIP-340 Schnorr private
/// scalar (`aux_32 = [0u8; 32]`), without double-hashing (round-trips with [`bip340_verify_raw`]).
#[inline]
pub fn bip340_sign_prehash(prv: &[u8], msg_hash: &[u8]) -> Result<[u8; 64], CryptoError> {
    bip340_sign_raw_with_aux(prv, msg_hash, &[0u8; 32])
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

/// What to do with a BIP-340 challenge hash that is not below the secp256k1 group order `n`.
///
/// The two rules differ for about one signature in 2^128.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bip340Challenge {
    /// Refuse the signature, as `btcec/v2/schnorr` does.
    RejectOversized,
    /// Reduce the hash modulo `n`, as BIP-340 specifies.
    ReduceModN,
}

/// Verifies a 64-byte BIP-340 Schnorr signature over a **raw 32-byte message digest**
/// without double-hashing, reducing the challenge hash modulo `n`.
pub fn bip340_verify_raw(
    msg_32: &[u8],
    pub_key_32: &[u8],
    sig_64: &[u8],
) -> Result<(), CryptoError> {
    bip340_verify_raw_with_mode(msg_32, pub_key_32, sig_64, Bip340Challenge::ReduceModN)
}

/// [`bip340_verify_raw`] with an explicit rule for challenge hashes `>= n`.
pub fn bip340_verify_raw_with_mode(
    msg_32: &[u8],
    pub_key_32: &[u8],
    sig_64: &[u8],
    mode: Bip340Challenge,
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
    let tag = Sha256::digest(b"BIP0340/challenge");
    let challenge = Sha256::new()
        .chain_update(tag)
        .chain_update(tag)
        .chain_update(&sig_64[..32])
        .chain_update(pub_key_32)
        .chain_update(msg_32)
        .finalize();
    bip340_verify_with_challenge(pub_key_32, sig_64, &challenge.into(), mode)
}

/// Verifies a BIP-340 signature against an explicit challenge hash.
///
/// Separate from [`bip340_verify_raw_with_mode`] because no known message hashes to a challenge
/// `>= n`, so the two rules can only be tested by supplying one.
pub fn bip340_verify_with_challenge(
    pub_key_32: &[u8],
    sig_64: &[u8],
    challenge: &[u8; 32],
    mode: Bip340Challenge,
) -> Result<(), CryptoError> {
    if sig_64.len() != 64 {
        return Err(CryptoError::InvalidSignatureLength {
            expected: 64,
            got: sig_64.len(),
        });
    }
    let mut s_bytes = [0u8; 32];
    s_bytes.copy_from_slice(&sig_64[32..]);
    let s = Option::<Scalar>::from(Scalar::from_repr(s_bytes.into()))
        .ok_or(CryptoError::InvalidBip340Signature)?;
    let pub_key = bip340_parse_pubkey(pub_key_32)?;
    let challenge = FieldBytes::from(*challenge);
    let e = match mode {
        Bip340Challenge::RejectOversized => Option::<Scalar>::from(Scalar::from_repr(challenge))
            .ok_or(CryptoError::InvalidBip340Signature)?,
        Bip340Challenge::ReduceModN => <Scalar as Reduce<U256>>::reduce_bytes(&challenge),
    };

    let nonce = ProjectivePoint::lincomb(
        &ProjectivePoint::GENERATOR,
        &s,
        &ProjectivePoint::from(*pub_key.as_affine()),
        &-e,
    )
    .to_affine();
    // `x()` is canonical, so an `r` at or above the field prime never matches.
    if bool::from(nonce.is_identity())
        || bool::from(nonce.y_is_odd())
        || nonce.x()[..] != sig_64[..32]
    {
        return Err(CryptoError::InvalidBip340Signature);
    }
    Ok(())
}

/// Alias for [`bip340_verify_raw`] matching v2 naming (`crypto::schnorr_verify_raw`).
#[inline]
pub fn schnorr_verify_raw(
    msg_32: &[u8],
    pub_key_32: &[u8],
    sig_64: &[u8],
) -> Result<(), CryptoError> {
    bip340_verify_raw(msg_32, pub_key_32, sig_64)
}

/// Decodes standard Base64 while silently ignoring `\r` and `\n` and allowing non-zero
/// trailing pad bits (requiring canonical padding), matching Go's
/// `encoding/base64.StdEncoding.DecodeString` (T5).
pub fn decode_base64_go_std(s: &str) -> Result<Vec<u8>, CryptoError> {
    base64::decode_base64(s).map_err(|e| CryptoError::InvalidBase64(e.to_string()))
}

/// Encodes `data` as standard padded Base64 (`encoding/base64.StdEncoding.EncodeToString`).
pub fn encode_base64_std(data: &[u8]) -> String {
    base64::encode_base64(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::expect_bytes;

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
    fn test_fill_random_bytes_and_hash160() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        fill_random_bytes(&mut a).unwrap();
        fill_random_bytes(&mut b).unwrap();
        assert_ne!(a, b);

        // HASH160(b"") = RIPEMD160(SHA256(b""))
        expect_bytes(&hash160(b""), "0xb472a266d0bd89c13706a4132ccfb16f7c3b9fcb");
    }

    #[test]
    fn test_ed25519_sign_verify_and_ptlc_point_lock() {
        let seed = [0x42u8; 32];
        let pk = ed25519_public_key(&seed);
        let msg = b"zenon network of momentum";
        let sig = ed25519_sign(&seed, msg);
        assert!(verify_ed25519(&pk, msg, &sig));
        assert!(!verify_ed25519(&pk, b"wrong", &sig));
        // PR #350: malformed lengths must return false without panicking.
        assert!(!verify_ed25519(&pk[..31], msg, &sig));
        assert!(!verify_ed25519(&pk, msg, &sig[..63]));
        assert!(check_ed25519_point_lock(&pk).is_ok());

        // Identity point (order 1, small-order) MUST be rejected by check_ed25519_point_lock.
        let mut identity = [0u8; 32];
        identity[0] = 1;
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

        assert!(secp256k1_verify_point_scalar(compressed.as_bytes(), &secret).is_ok());
        assert!(secp256k1_verify_point_scalar(compressed.as_bytes(), &[0u8; 32]).is_err());
        assert!(secp256k1_verify_point_scalar(compressed.as_bytes(), &[0xffu8; 32]).is_err());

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

        assert!(schnorr_verify_raw(&msg32, &pk_bytes, &sig.to_bytes()).is_ok());
        assert!(schnorr_verify_raw(b"too short", &pk_bytes, &sig.to_bytes()).is_err());

        for bad_len in [0usize, 16, 31, 63, 65] {
            let bad_sig = vec![0xABu8; bad_len];
            assert_eq!(
                schnorr_verify_raw(&msg32, &pk_bytes, &bad_sig),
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

        // T5: Non-zero trailing pad bits MUST be accepted.
        assert_eq!(decode_base64_go_std("QUI=").unwrap(), b"AB");
        assert_eq!(decode_base64_go_std("QUJ=").unwrap(), b"AB");
        assert_eq!(decode_base64_go_std("QQ==").unwrap(), b"A");
        assert_eq!(decode_base64_go_std("QR==").unwrap(), b"A");

        let sig64 = [0x5Au8; 64];
        let canonical64 = encode_base64_std(&sig64);
        assert_eq!(canonical64.len(), 88);
        assert!(canonical64.ends_with("=="));
        let mut non_canonical64 = canonical64.into_bytes();
        assert_eq!(non_canonical64[85], b'g');
        non_canonical64[85] = b'v';
        assert_eq!(
            decode_base64_go_std(&String::from_utf8(non_canonical64).unwrap()).unwrap(),
            sig64
        );

        let sig65 = [0x5Au8; 65];
        let canonical65 = encode_base64_std(&sig65);
        assert_eq!(canonical65.len(), 88);
        assert!(canonical65.ends_with('=') && !canonical65.ends_with("=="));
        let mut non_canonical65 = canonical65.into_bytes();
        assert_eq!(non_canonical65[86], b'o');
        non_canonical65[86] = b'r';
        assert_eq!(
            decode_base64_go_std(&String::from_utf8(non_canonical65).unwrap()).unwrap(),
            sig65
        );

        assert_eq!(decode_base64_go_std("QU\nI=").unwrap(), b"AB");
        assert_eq!(decode_base64_go_std("QUI\n=").unwrap(), b"AB");
        assert_eq!(decode_base64_go_std("QUI=\n").unwrap(), b"AB");
        assert_eq!(decode_base64_go_std("\r\nQ\r\nU\nJ\r=\n").unwrap(), b"AB");

        assert!(decode_base64_go_std("QUI").is_err());
        assert!(decode_base64_go_std("QQ").is_err());
        assert!(decode_base64_go_std("QUI==").is_err());
        assert!(decode_base64_go_std("QQ===").is_err());
        assert!(decode_base64_go_std("====").is_err());
        assert!(decode_base64_go_std("Q===").is_err());
        assert!(decode_base64_go_std("QUI=A").is_err());
        assert!(decode_base64_go_std("QQ==!").is_err());
        assert!(decode_base64_go_std("QUI= ").is_err());
    }

    #[test]
    fn test_sha3_stream_matches_one_shot_across_chunk_boundaries() {
        assert_eq!(Sha3Stream::default().finalize(), sha3_256(b""));
        assert_eq!(
            Sha3Stream::new().finalize_hash(),
            crate::types::Hash(sha3_256(b""))
        );

        // Cross the 136-byte SHA3-256 rate boundary multiple times with irregular chunk sizes.
        let payload: Vec<u8> = (0u32..512)
            .map(|i| (i.wrapping_mul(37) & 0xff) as u8)
            .collect();
        let expected = sha3_256(&payload);

        for chunk_len in [1usize, 7, 135, 136, 137, 272, 512] {
            let mut s = Sha3Stream::new();
            for chunk in payload.chunks(chunk_len) {
                s.update(chunk);
            }
            assert_eq!(s.clone().finalize(), expected);
            assert_eq!(s.finalize_hash(), crate::types::Hash(expected));
        }

        // Cloned streams branch independently without cross-talk.
        let mut base = Sha3Stream::new();
        base.update(b"zenon-");
        let mut a = base.clone();
        let mut b = base;
        a.update(b"alpha");
        b.update(b"beta");
        assert_eq!(a.finalize(), sha3_256(b"zenon-alpha"));
        assert_eq!(b.finalize(), sha3_256(b"zenon-beta"));
    }

    #[test]
    fn test_secp256k1_and_bip340_signing_wrappers_roundtrip() {
        let mut prv = [0u8; 32];
        prv[31] = 0x2a;
        let msg = keccak256_bytes(b"zenon swap / bridge / ptlc digest");

        // secp256k1 pubkey derivation (uncompressed + compressed) and recoverable signing.
        let uncompressed = secp256k1_pubkey_uncompressed(&prv).unwrap();
        let compressed = secp256k1_pubkey_compressed(&prv).unwrap();
        assert_eq!(uncompressed[0], 0x04);
        assert!(compressed[0] == 0x02 || compressed[0] == 0x03);
        assert_eq!(
            secp256k1_decompress_pubkey(&compressed).unwrap(),
            uncompressed
        );

        let sig65 = secp256k1_sign_prehash_recoverable(&prv, &msg).unwrap();
        assert!(sig65[64] <= 3);
        assert_eq!(
            secp256k1_recover_pubkey(&msg, &sig65).unwrap(),
            uncompressed
        );

        // BIP-340 x-only pubkey derivation and prehash/aux signing round-trip with `bip340_verify_raw`.
        let xonly = bip340_pubkey(&prv).unwrap();
        let sig_zero_aux = bip340_sign_prehash(&prv, &msg).unwrap();
        assert!(bip340_verify_raw(&msg, &xonly, &sig_zero_aux).is_ok());

        let alt_aux = [0x55u8; 32];
        let sig_alt_aux = bip340_sign_raw_with_aux(&prv, &msg, &alt_aux).unwrap();
        assert!(bip340_verify_raw(&msg, &xonly, &sig_alt_aux).is_ok());
        assert_ne!(sig_zero_aux, sig_alt_aux);

        // Length & invalid-scalar validation.
        assert_eq!(
            secp256k1_pubkey_uncompressed(&[1u8; 31]),
            Err(CryptoError::InvalidScalarLength {
                expected: 32,
                got: 31,
            })
        );
        assert_eq!(
            secp256k1_pubkey_compressed(&[0u8; 32]),
            Err(CryptoError::InvalidSecp256k1Scalar)
        );
        assert_eq!(
            secp256k1_sign_prehash_recoverable(&prv, b"short"),
            Err(CryptoError::InvalidMessageLength {
                expected: 32,
                got: 5,
            })
        );
        assert_eq!(
            bip340_pubkey(&[0xffu8; 32]),
            Err(CryptoError::InvalidSecp256k1Scalar)
        );
        assert_eq!(
            bip340_sign_prehash(&prv, b"short"),
            Err(CryptoError::InvalidMessageLength {
                expected: 32,
                got: 5,
            })
        );
        assert_eq!(
            bip340_sign_raw_with_aux(&[0u8; 32], &msg, &alt_aux),
            Err(CryptoError::InvalidSecp256k1Scalar)
        );
    }
}
