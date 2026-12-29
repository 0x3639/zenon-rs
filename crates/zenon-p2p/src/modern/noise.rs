//! Noise XX (`Noise_XX_25519_ChaChaPoly_SHA256`) transport security for P2P-A (`/noise`).
//!
//! 100% wire-compatible with `go-libp2p` and `rust-libp2p`:
//! - Handshake pattern `XX` (`-> e`, `<- e, ee, s, es`, `-> s, se`) with 2-byte big-endian length framing.
//! - X25519 ECDH via `curve25519-dalek` (`MontgomeryPoint::mul_clamped`) with RFC 7748 all-zero
//!   shared-secret rejection.
//! - RFC 8439 ChaCha20-Poly1305 AEAD (`chacha20poly1305.rs`) and HKDF-SHA256 (`hmac` + `sha2`).
//! - libp2p `NoiseHandshakePayload` protobuf supporting BOTH **Secp256k1** (ASN.1 DER ECDSA-SHA256)
//!   and **Ed25519** (RFC 8032) peer identities, verifying `"noise-libp2p-static-key:" || static_dh_pub`
//!   and deriving exact libp2p identity/sha2-256 multihash [`ModernPeerId`]s.

#![forbid(unsafe_code)]

use std::fmt;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use curve25519_dalek::constants::X25519_BASEPOINT;
use curve25519_dalek::montgomery::MontgomeryPoint;
use hmac::{Hmac, Mac};
use k256::ecdsa::signature::{Signer as _, Verifier as _};
use k256::ecdsa::{
    Signature as SecpSignature, SigningKey as SecpSigningKey, VerifyingKey as SecpVerifyingKey,
};
use k256::elliptic_curve::zeroize::Zeroize;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use zenon_common::crypto::{ed25519_public_key, ed25519_sign, ed25519_verify, fill_random_bytes};
use zenon_common::protowire::{
    decode_bytes, decode_tag, decode_varint, encode_bytes_field, encode_u64_field,
    skip_field_iterative, WireType,
};

use super::chacha20poly1305::{self, AeadError, TAG_LEN};
use super::recovered;
use crate::discover::{pubkey_id, NodeId};

/// Multistream protocol ID for libp2p Noise transport security.
pub const NOISE_PROTOCOL_ID: &str = "/noise";

/// Noise protocol name (`len == 32`, used verbatim as initial `h` and `ck`).
const NOISE_PROTOCOL_NAME: &[u8; 32] = b"Noise_XX_25519_ChaChaPoly_SHA256";

/// Domain-separation prefix signed by the libp2p identity key over the Noise static X25519 pubkey.
const STATIC_KEY_SIG_PREFIX: &[u8] = b"noise-libp2p-static-key:";

/// Maximum Noise frame size on the wire (2-byte BE length header).
pub const MAX_NOISE_FRAME_LEN: usize = u16::MAX as usize;

/// Maximum plaintext bytes per Noise transport frame (`65535 - 16`).
pub const MAX_NOISE_PLAINTEXT_LEN: usize = MAX_NOISE_FRAME_LEN - TAG_LEN;

/// libp2p `crypto.pb.KeyType` enum values.
pub const KEY_TYPE_ED25519: u64 = 1;
pub const KEY_TYPE_SECP256K1: u64 = 2;

const MULTIHASH_IDENTITY_CODE: u8 = 0x00;
const MULTIHASH_SHA2_256_CODE: u8 = 0x12;
const MAX_INLINE_KEY_LEN: usize = 42;

type HmacSha256 = Hmac<Sha256>;

/// Error returned during Noise XX handshake or transport encryption/decryption.
#[derive(Debug)]
pub enum NoiseError {
    Io(io::Error),
    Aead(AeadError),
    Rng(String),
    InvalidDhOutput,
    NonceOverflow,
    FrameTooLarge(usize),
    /// A handshake message ends before its keys do.
    ShortMessage,
    InvalidHandshakePayload(String),
    UnsupportedKeyType(u64),
    InvalidIdentityKey(String),
    InvalidIdentitySignature,
    PeerIdMismatch {
        expected: String,
        actual: String,
    },
}

impl fmt::Display for NoiseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "noise io error: {e}"),
            Self::Aead(e) => write!(f, "noise aead error: {e}"),
            Self::Rng(e) => write!(f, "noise rng error: {e}"),
            Self::InvalidDhOutput => f.write_str("noise: all-zero X25519 shared secret"),
            Self::NonceOverflow => f.write_str("noise: transport nonce exhausted"),
            Self::FrameTooLarge(n) => {
                write!(f, "noise: frame length {n} exceeds {MAX_NOISE_FRAME_LEN}")
            }
            Self::ShortMessage => f.write_str("noise: message is too short"),
            Self::InvalidHandshakePayload(e) => write!(f, "noise: invalid handshake payload: {e}"),
            Self::UnsupportedKeyType(t) => write!(f, "noise: unsupported libp2p key type {t}"),
            Self::InvalidIdentityKey(e) => write!(f, "noise: invalid identity public key: {e}"),
            Self::InvalidIdentitySignature => {
                f.write_str("noise: static key identity signature verification failed")
            }
            Self::PeerIdMismatch { expected, actual } => {
                write!(
                    f,
                    "noise: remote peer id mismatch (expected {expected}, got {actual})"
                )
            }
        }
    }
}

impl std::error::Error for NoiseError {}

impl From<io::Error> for NoiseError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<AeadError> for NoiseError {
    fn from(err: AeadError) -> Self {
        Self::Aead(err)
    }
}

/// Wire-exact libp2p multihash PeerId (identity multihash for keys `<= 42` protobuf bytes,
/// sha2-256 multihash otherwise).
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModernPeerId(Vec<u8>);

impl fmt::Debug for ModernPeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ModernPeerId({})",
            zenon_common::encoding::hex::encode_hex(&self.0)
        )
    }
}

impl fmt::Display for ModernPeerId {
    /// Canonical libp2p text form: base58btc of the multihash bytes (`16Uiu2...` for secp256k1,
    /// `12D3KooW...` for Ed25519), identical to `go-libp2p` `peer.ID.String()`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&super::multiaddr::base58_encode(&self.0))
    }
}

impl std::str::FromStr for ModernPeerId {
    type Err = NoiseError;

    /// `peer.Decode`: a multihash in base58btc (`Qm...`, `1...`) or the CID of the key.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let raw = if s.starts_with("Qm") || s.starts_with('1') {
            super::multiaddr::base58_decode(s).map_err(|_| "input isn't valid multihash".into())
        } else {
            super::cid::peer_id_of_cid(s)
        };
        Self::from_bytes(&raw.map_err(NoiseError::InvalidIdentityKey)?)
    }
}

impl ModernPeerId {
    /// Derives the canonical libp2p PeerId bytes from a protobuf-encoded `crypto.pb.PublicKey`.
    #[must_use]
    pub fn from_public_key_proto(pub_key_pb: &[u8]) -> Self {
        if pub_key_pb.len() <= MAX_INLINE_KEY_LEN {
            let mut out = Vec::with_capacity(2 + pub_key_pb.len());
            out.push(MULTIHASH_IDENTITY_CODE);
            out.push(pub_key_pb.len() as u8);
            out.extend_from_slice(pub_key_pb);
            Self(out)
        } else {
            let digest = Sha256::digest(pub_key_pb);
            let mut out = Vec::with_capacity(2 + 32);
            out.push(MULTIHASH_SHA2_256_CODE);
            out.push(32);
            out.extend_from_slice(&digest);
            Self(out)
        }
    }

    /// Wraps raw multihash PeerId bytes, accepting the multihashes that go-multiaddr takes for
    /// libp2p PeerIds: an identity multihash (`0x00 || len || key`, here with a `len` of one byte)
    /// or a sha2-256 multihash (`0x12 || 0x20 || digest`), with the declared length matching the
    /// payload. Nothing else is copied, however long it is: others may have chosen it.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, NoiseError> {
        if bytes.len() < 2 {
            return Err(NoiseError::InvalidIdentityKey(
                "peer id multihash too short".into(),
            ));
        }
        let code = bytes[0];
        let len = bytes[1] as usize;
        let ok = match code {
            MULTIHASH_IDENTITY_CODE => len < 0x80 && bytes.len() == 2 + len,
            MULTIHASH_SHA2_256_CODE => len == 32 && bytes.len() == 34,
            _ => false,
        };
        if !ok {
            return Err(NoiseError::InvalidIdentityKey(format!(
                "unsupported peer id multihash (code {code:#04x}, len {len}, total {})",
                bytes.len()
            )));
        }
        Ok(Self(bytes.to_vec()))
    }

    /// Returns the raw multihash PeerId bytes (matches `libp2p::PeerId::to_bytes()` 1:1).
    #[inline]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Consumes `self` into its raw multihash bytes.
    #[inline]
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    /// Extracts the 64-byte Zenon/devp2p [`NodeId`] if this PeerId embeds a Secp256k1 identity key.
    pub fn to_secp256k1_node_id(&self) -> Result<NodeId, NoiseError> {
        if self.0.len() < 2 || self.0[0] != MULTIHASH_IDENTITY_CODE {
            return Err(NoiseError::InvalidIdentityKey(
                "peer id is not an identity multihash".into(),
            ));
        }
        let digest_len = self.0[1] as usize;
        if self.0.len() != 2 + digest_len {
            return Err(NoiseError::InvalidIdentityKey(
                "malformed identity multihash length".into(),
            ));
        }
        let pk = ModernPublicKey::decode_protobuf(&self.0[2..])?;
        match pk {
            ModernPublicKey::Secp256k1(compressed) => {
                let vk = SecpVerifyingKey::from_sec1_bytes(&compressed)
                    .map_err(|e| NoiseError::InvalidIdentityKey(e.to_string()))?;
                Ok(pubkey_id(&vk))
            }
            ModernPublicKey::Ed25519(_) => Err(NoiseError::InvalidIdentityKey(
                "peer id is Ed25519, not Secp256k1".into(),
            )),
        }
    }
}

/// Decoded libp2p public key (supports BOTH Secp256k1 and Ed25519).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModernPublicKey {
    /// 32-byte Ed25519 public key.
    Ed25519([u8; 32]),
    /// 33-byte SEC1 compressed Secp256k1 public key.
    Secp256k1([u8; 33]),
}

impl ModernPublicKey {
    /// Encodes as libp2p `crypto.pb.PublicKey` protobuf (`field 1 = Type`, `field 2 = Data`).
    #[must_use]
    pub fn encode_protobuf(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(40);
        match self {
            Self::Ed25519(pk) => {
                encode_u64_field(1, KEY_TYPE_ED25519, &mut out);
                encode_bytes_field(2, pk, &mut out);
            }
            Self::Secp256k1(pk) => {
                encode_u64_field(1, KEY_TYPE_SECP256K1, &mut out);
                encode_bytes_field(2, pk, &mut out);
            }
        }
        out
    }

    /// Decodes a libp2p `crypto.pb.PublicKey` protobuf message.
    pub fn decode_protobuf(mut input: &[u8]) -> Result<Self, NoiseError> {
        let mut key_type: Option<u64> = None;
        let mut data: Option<Vec<u8>> = None;
        while !input.is_empty() {
            let (field_num, wire_type) = decode_tag(&mut input)
                .map_err(|e| NoiseError::InvalidIdentityKey(e.to_string()))?;
            match (field_num, wire_type) {
                (1, WireType::Varint) => {
                    key_type = Some(
                        decode_varint(&mut input)
                            .map_err(|e| NoiseError::InvalidIdentityKey(e.to_string()))?,
                    );
                }
                (2, WireType::Bytes) => {
                    data = Some(
                        decode_bytes(&mut input)
                            .map_err(|e| NoiseError::InvalidIdentityKey(e.to_string()))?
                            .to_vec(),
                    );
                }
                _ => {
                    skip_field_iterative(wire_type, field_num, &mut input)
                        .map_err(|e| NoiseError::InvalidIdentityKey(e.to_string()))?;
                }
            }
        }
        let kt = key_type
            .ok_or_else(|| NoiseError::InvalidIdentityKey("missing KeyType field".into()))?;
        let raw =
            data.ok_or_else(|| NoiseError::InvalidIdentityKey("missing Data field".into()))?;
        match kt {
            KEY_TYPE_ED25519 => {
                let arr: [u8; 32] = raw.try_into().map_err(|_| {
                    NoiseError::InvalidIdentityKey("Ed25519 pubkey must be 32 bytes".into())
                })?;
                Ok(Self::Ed25519(arr))
            }
            KEY_TYPE_SECP256K1 => {
                let arr: [u8; 33] = raw.try_into().map_err(|_| {
                    NoiseError::InvalidIdentityKey(
                        "Secp256k1 compressed pubkey must be 33 bytes".into(),
                    )
                })?;
                // Validate curve point on decode.
                let _ = SecpVerifyingKey::from_sec1_bytes(&arr)
                    .map_err(|e| NoiseError::InvalidIdentityKey(e.to_string()))?;
                Ok(Self::Secp256k1(arr))
            }
            other => Err(NoiseError::UnsupportedKeyType(other)),
        }
    }

    /// Derives the canonical [`ModernPeerId`] for this public key.
    #[must_use]
    pub fn to_peer_id(&self) -> ModernPeerId {
        ModernPeerId::from_public_key_proto(&self.encode_protobuf())
    }

    /// Verifies a libp2p identity signature over `message`.
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        match self {
            Self::Ed25519(pk) => ed25519_verify(pk, message, signature),
            Self::Secp256k1(pk) => {
                let Ok(vk) = SecpVerifyingKey::from_sec1_bytes(pk) else {
                    return false;
                };
                let Ok(sig) = SecpSignature::from_der(signature) else {
                    return false;
                };
                let normalized = sig.normalize_s().unwrap_or(sig);
                vk.verify(message, &normalized).is_ok()
            }
        }
    }
}

/// Local libp2p peer identity keypair supporting BOTH Secp256k1 and Ed25519.
#[derive(Clone)]
pub enum ModernIdentity {
    /// Secp256k1 ECDSA keypair (default Zenon node keypair).
    Secp256k1(SecpSigningKey),
    /// Ed25519 32-byte secret seed (standard libp2p Ed25519 peer identity).
    Ed25519([u8; 32]),
}

impl fmt::Debug for ModernIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Secp256k1(_) => write!(f, "ModernIdentity::Secp256k1({})", self.peer_id()),
            Self::Ed25519(_) => write!(f, "ModernIdentity::Ed25519({})", self.peer_id()),
        }
    }
}

impl ModernIdentity {
    /// Generates a fresh random Secp256k1 identity via OS CSPRNG.
    pub fn generate_secp256k1() -> Result<Self, NoiseError> {
        let mut bytes = [0u8; 32];
        loop {
            fill_random_bytes(&mut bytes).map_err(|e| NoiseError::Rng(e.to_string()))?;
            if let Ok(sk) = SecpSigningKey::from_slice(&bytes) {
                bytes.zeroize();
                return Ok(Self::Secp256k1(sk));
            }
        }
    }

    /// Generates a fresh random Ed25519 identity via OS CSPRNG.
    pub fn generate_ed25519() -> Result<Self, NoiseError> {
        let mut seed = [0u8; 32];
        fill_random_bytes(&mut seed).map_err(|e| NoiseError::Rng(e.to_string()))?;
        Ok(Self::Ed25519(seed))
    }

    /// Returns the public key corresponding to this identity.
    #[must_use]
    pub fn public_key(&self) -> ModernPublicKey {
        match self {
            Self::Secp256k1(sk) => {
                let encoded = sk.verifying_key().to_encoded_point(true);
                let mut arr = [0u8; 33];
                arr.copy_from_slice(encoded.as_bytes());
                ModernPublicKey::Secp256k1(arr)
            }
            Self::Ed25519(seed) => ModernPublicKey::Ed25519(ed25519_public_key(seed)),
        }
    }

    /// Returns the canonical [`ModernPeerId`] for this identity.
    #[must_use]
    pub fn peer_id(&self) -> ModernPeerId {
        self.public_key().to_peer_id()
    }

    /// Signs `message` in libp2p wire format (ASN.1 DER ECDSA-SHA256 for Secp256k1, 64-byte
    /// RFC 8032 for Ed25519).
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        match self {
            Self::Secp256k1(sk) => {
                let sig: SecpSignature = sk.sign(message);
                sig.to_der().as_bytes().to_vec()
            }
            Self::Ed25519(seed) => ed25519_sign(seed, message).to_vec(),
        }
    }
}

/// Encodes a libp2p `NoiseHandshakePayload` signing `"noise-libp2p-static-key:" || static_dh_pub`.
#[must_use]
pub fn build_handshake_payload(identity: &ModernIdentity, static_dh_pub: &[u8; 32]) -> Vec<u8> {
    let mut sig_msg = Vec::with_capacity(STATIC_KEY_SIG_PREFIX.len() + 32);
    sig_msg.extend_from_slice(STATIC_KEY_SIG_PREFIX);
    sig_msg.extend_from_slice(static_dh_pub);
    let identity_sig = identity.sign(&sig_msg);
    let identity_key_pb = identity.public_key().encode_protobuf();

    let mut payload = Vec::with_capacity(identity_key_pb.len() + identity_sig.len() + 16);
    encode_bytes_field(1, &identity_key_pb, &mut payload);
    encode_bytes_field(2, &identity_sig, &mut payload);
    payload
}

/// Verifies a remote `NoiseHandshakePayload` against `remote_static_dh_pub` and returns the
/// authenticated `(ModernPublicKey, ModernPeerId)`.
pub fn verify_handshake_payload(
    mut payload: &[u8],
    remote_static_dh_pub: &[u8; 32],
) -> Result<(ModernPublicKey, ModernPeerId), NoiseError> {
    let mut identity_key_pb: Option<Vec<u8>> = None;
    let mut identity_sig: Option<Vec<u8>> = None;

    while !payload.is_empty() {
        let (field_num, wire_type) = decode_tag(&mut payload)
            .map_err(|e| NoiseError::InvalidHandshakePayload(e.to_string()))?;
        match (field_num, wire_type) {
            (1, WireType::Bytes) => {
                identity_key_pb = Some(
                    decode_bytes(&mut payload)
                        .map_err(|e| NoiseError::InvalidHandshakePayload(e.to_string()))?
                        .to_vec(),
                );
            }
            (2, WireType::Bytes) => {
                identity_sig = Some(
                    decode_bytes(&mut payload)
                        .map_err(|e| NoiseError::InvalidHandshakePayload(e.to_string()))?
                        .to_vec(),
                );
            }
            _ => {
                skip_field_iterative(wire_type, field_num, &mut payload)
                    .map_err(|e| NoiseError::InvalidHandshakePayload(e.to_string()))?;
            }
        }
    }

    let key_pb = identity_key_pb
        .ok_or_else(|| NoiseError::InvalidHandshakePayload("missing identity_key".into()))?;
    let sig = identity_sig
        .ok_or_else(|| NoiseError::InvalidHandshakePayload("missing identity_sig".into()))?;

    let pub_key = ModernPublicKey::decode_protobuf(&key_pb)?;
    let mut sig_msg = Vec::with_capacity(STATIC_KEY_SIG_PREFIX.len() + 32);
    sig_msg.extend_from_slice(STATIC_KEY_SIG_PREFIX);
    sig_msg.extend_from_slice(remote_static_dh_pub);

    if !pub_key.verify(&sig_msg, &sig) {
        return Err(NoiseError::InvalidIdentitySignature);
    }

    // Derive PeerId strictly from canonical re-encoded protobuf bytes (matching rust-libp2p)
    // so reordered/unknown protobuf fields on the wire cannot forge an alternate PeerId.
    let peer_id = pub_key.to_peer_id();
    Ok((pub_key, peer_id))
}

struct X25519Keypair {
    priv_key: [u8; 32],
    pub_key: [u8; 32],
}

impl Drop for X25519Keypair {
    fn drop(&mut self) {
        self.priv_key.zeroize();
        self.pub_key.zeroize();
    }
}

impl X25519Keypair {
    fn generate() -> Result<Self, NoiseError> {
        let mut priv_key = [0u8; 32];
        fill_random_bytes(&mut priv_key).map_err(|e| NoiseError::Rng(e.to_string()))?;
        let pub_key = X25519_BASEPOINT.mul_clamped(priv_key).to_bytes();
        Ok(Self { priv_key, pub_key })
    }

    fn dh(&self, remote_pub: &[u8; 32]) -> Result<[u8; 32], NoiseError> {
        let out = MontgomeryPoint(*remote_pub)
            .mul_clamped(self.priv_key)
            .to_bytes();
        let mut nonzero = 0u8;
        for &b in &out {
            nonzero |= b;
        }
        if nonzero == 0 {
            return Err(NoiseError::InvalidDhOutput);
        }
        Ok(out)
    }
}

fn hmac_sha256(key: &[u8], data: &[&[u8]]) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key size");
    for chunk in data {
        mac.update(chunk);
    }
    mac.finalize().into_bytes().into()
}

fn hkdf2(chaining_key: &[u8; 32], ikm: &[u8]) -> ([u8; 32], [u8; 32]) {
    let mut temp_key = hmac_sha256(chaining_key, &[ikm]);
    let out1 = hmac_sha256(&temp_key, &[&[0x01]]);
    let out2 = hmac_sha256(&temp_key, &[&out1, &[0x02]]);
    temp_key.zeroize();
    (out1, out2)
}

#[inline]
fn noise_nonce(n: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[4..12].copy_from_slice(&n.to_le_bytes());
    nonce
}

/// Stateful Noise cipher half (one direction: send OR receive).
pub struct CipherState {
    key: [u8; 32],
    nonce: u64,
}

impl Drop for CipherState {
    fn drop(&mut self) {
        self.key.zeroize();
        self.nonce = 0;
    }
}

impl CipherState {
    fn new(key: [u8; 32]) -> Self {
        Self { key, nonce: 0 }
    }

    fn encrypt_with_ad(&mut self, ad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if self.nonce == u64::MAX {
            return Err(NoiseError::NonceOverflow);
        }
        let n = noise_nonce(self.nonce);
        let ct = chacha20poly1305::encrypt(&self.key, &n, ad, plaintext)?;
        self.nonce += 1;
        Ok(ct)
    }

    fn decrypt_with_ad(&mut self, ad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if self.nonce == u64::MAX {
            return Err(NoiseError::NonceOverflow);
        }
        let n = noise_nonce(self.nonce);
        let pt = chacha20poly1305::decrypt(&self.key, &n, ad, ciphertext)?;
        self.nonce += 1;
        Ok(pt)
    }
}

struct SymmetricState {
    h: [u8; 32],
    ck: [u8; 32],
    cipher: Option<CipherState>,
}

impl Drop for SymmetricState {
    fn drop(&mut self) {
        self.h.zeroize();
        self.ck.zeroize();
    }
}

impl SymmetricState {
    fn new() -> Self {
        let mut s = Self {
            h: *NOISE_PROTOCOL_NAME,
            ck: *NOISE_PROTOCOL_NAME,
            cipher: None,
        };
        // Empty prologue per libp2p Noise spec.
        s.mix_hash(&[]);
        s
    }

    fn mix_hash(&mut self, data: &[u8]) {
        let mut hasher = Sha256::new();
        hasher.update(self.h);
        hasher.update(data);
        self.h = hasher.finalize().into();
    }

    fn mix_key(&mut self, ikm: &[u8]) {
        let (new_ck, temp_k) = hkdf2(&self.ck, ikm);
        self.ck = new_ck;
        self.cipher = Some(CipherState::new(temp_k));
    }

    fn encrypt_and_hash(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let out = match self.cipher.as_mut() {
            Some(c) => c.encrypt_with_ad(&self.h, plaintext)?,
            None => plaintext.to_vec(),
        };
        self.mix_hash(&out);
        Ok(out)
    }

    fn decrypt_and_hash(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let pt = match self.cipher.as_mut() {
            Some(c) => c.decrypt_with_ad(&self.h, ciphertext)?,
            None => ciphertext.to_vec(),
        };
        self.mix_hash(ciphertext);
        Ok(pt)
    }

    fn split(self) -> (CipherState, CipherState) {
        let (k1, k2) = hkdf2(&self.ck, &[]);
        (CipherState::new(k1), CipherState::new(k2))
    }
}

async fn write_noise_frame<W: AsyncWrite + Unpin>(
    io: &mut W,
    frame: &[u8],
) -> Result<(), NoiseError> {
    if frame.len() > MAX_NOISE_FRAME_LEN {
        return Err(NoiseError::FrameTooLarge(frame.len()));
    }
    let len_be = (frame.len() as u16).to_be_bytes();
    io.write_all(&len_be).await?;
    io.write_all(frame).await?;
    io.flush().await?;
    Ok(())
}

async fn read_noise_frame<R: AsyncRead + Unpin>(io: &mut R) -> Result<Vec<u8>, NoiseError> {
    let mut len_be = [0u8; 2];
    io.read_exact(&mut len_be).await?;
    let len = u16::from_be_bytes(len_be) as usize;
    let mut buf = vec![0u8; len];
    io.read_exact(&mut buf).await?;
    Ok(buf)
}

/// Output of a completed Noise XX handshake: authenticated remote identity + encrypted stream.
pub struct NoiseHandshakeOutput<S> {
    pub stream: NoiseStream<S>,
    pub remote_public_key: ModernPublicKey,
    pub remote_peer_id: ModernPeerId,
}

/// Runs initiator-side `Noise_XX_25519_ChaChaPoly_SHA256` handshake over `io`.
pub async fn handshake_initiator<S>(
    io: S,
    local_identity: &ModernIdentity,
    expected_peer_id: Option<&ModernPeerId>,
) -> Result<NoiseHandshakeOutput<S>, NoiseError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    recovered(initiate(io, local_identity, expected_peer_id)).await
}

async fn initiate<S>(
    mut io: S,
    local_identity: &ModernIdentity,
    expected_peer_id: Option<&ModernPeerId>,
) -> Result<NoiseHandshakeOutput<S>, NoiseError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let static_kp = X25519Keypair::generate()?;
    let eph_kp = X25519Keypair::generate()?;
    let mut ss = SymmetricState::new();

    // -> e
    let mut msg1 = Vec::with_capacity(32);
    msg1.extend_from_slice(&eph_kp.pub_key);
    ss.mix_hash(&eph_kp.pub_key);
    let p1 = ss.encrypt_and_hash(&[])?;
    msg1.extend_from_slice(&p1);
    write_noise_frame(&mut io, &msg1).await?;

    // <- e, ee, s, es, payload
    let msg2 = read_noise_frame(&mut io).await?;
    if msg2.len() < 32 + 32 + TAG_LEN {
        return Err(NoiseError::ShortMessage);
    }
    let mut re = [0u8; 32];
    re.copy_from_slice(&msg2[..32]);
    ss.mix_hash(&re);

    let mut ee = eph_kp.dh(&re)?;
    ss.mix_key(&ee);
    ee.zeroize();

    let rs_bytes = ss.decrypt_and_hash(&msg2[32..32 + 32 + TAG_LEN])?;
    let rs: [u8; 32] = rs_bytes
        .try_into()
        .map_err(|_| NoiseError::InvalidHandshakePayload("bad remote static key len".into()))?;

    let mut es = eph_kp.dh(&rs)?;
    ss.mix_key(&es);
    es.zeroize();

    let remote_payload = ss.decrypt_and_hash(&msg2[32 + 32 + TAG_LEN..])?;
    let (remote_public_key, remote_peer_id) = verify_handshake_payload(&remote_payload, &rs)?;
    if let Some(expected) = expected_peer_id {
        if expected != &remote_peer_id {
            return Err(NoiseError::PeerIdMismatch {
                expected: expected.to_string(),
                actual: remote_peer_id.to_string(),
            });
        }
    }

    // -> s, se, payload
    let enc_s = ss.encrypt_and_hash(&static_kp.pub_key)?;
    let mut se = static_kp.dh(&re)?;
    ss.mix_key(&se);
    se.zeroize();

    let local_payload = build_handshake_payload(local_identity, &static_kp.pub_key);
    let enc_payload = ss.encrypt_and_hash(&local_payload)?;

    let mut msg3 = Vec::with_capacity(enc_s.len() + enc_payload.len());
    msg3.extend_from_slice(&enc_s);
    msg3.extend_from_slice(&enc_payload);
    write_noise_frame(&mut io, &msg3).await?;

    let (send_cipher, recv_cipher) = ss.split();
    Ok(NoiseHandshakeOutput {
        stream: NoiseStream::new(io, send_cipher, recv_cipher),
        remote_public_key,
        remote_peer_id,
    })
}

/// Runs responder-side `Noise_XX_25519_ChaChaPoly_SHA256` handshake over `io`.
pub async fn handshake_responder<S>(
    io: S,
    local_identity: &ModernIdentity,
) -> Result<NoiseHandshakeOutput<S>, NoiseError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    recovered(respond(io, local_identity)).await
}

async fn respond<S>(
    mut io: S,
    local_identity: &ModernIdentity,
) -> Result<NoiseHandshakeOutput<S>, NoiseError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let static_kp = X25519Keypair::generate()?;
    let eph_kp = X25519Keypair::generate()?;
    let mut ss = SymmetricState::new();

    // <- e
    let msg1 = read_noise_frame(&mut io).await?;
    if msg1.len() < 32 {
        return Err(NoiseError::InvalidHandshakePayload(
            "noise msg1 truncated".into(),
        ));
    }
    let mut re = [0u8; 32];
    re.copy_from_slice(&msg1[..32]);
    ss.mix_hash(&re);
    let _ = ss.decrypt_and_hash(&msg1[32..])?;

    // -> e, ee, s, es, payload
    ss.mix_hash(&eph_kp.pub_key);
    let mut ee = eph_kp.dh(&re)?;
    ss.mix_key(&ee);
    ee.zeroize();

    let enc_s = ss.encrypt_and_hash(&static_kp.pub_key)?;
    let mut es = static_kp.dh(&re)?;
    ss.mix_key(&es);
    es.zeroize();

    let local_payload = build_handshake_payload(local_identity, &static_kp.pub_key);
    let enc_payload = ss.encrypt_and_hash(&local_payload)?;

    let mut msg2 = Vec::with_capacity(32 + enc_s.len() + enc_payload.len());
    msg2.extend_from_slice(&eph_kp.pub_key);
    msg2.extend_from_slice(&enc_s);
    msg2.extend_from_slice(&enc_payload);
    write_noise_frame(&mut io, &msg2).await?;

    // <- s, se, payload
    let msg3 = read_noise_frame(&mut io).await?;
    if msg3.len() < 32 + TAG_LEN + TAG_LEN {
        return Err(NoiseError::InvalidHandshakePayload(
            "noise msg3 truncated".into(),
        ));
    }
    let rs_bytes = ss.decrypt_and_hash(&msg3[..32 + TAG_LEN])?;
    let rs: [u8; 32] = rs_bytes
        .try_into()
        .map_err(|_| NoiseError::InvalidHandshakePayload("bad initiator static key len".into()))?;

    let mut se = eph_kp.dh(&rs)?;
    ss.mix_key(&se);
    se.zeroize();

    let remote_payload = ss.decrypt_and_hash(&msg3[32 + TAG_LEN..])?;
    let (remote_public_key, remote_peer_id) = verify_handshake_payload(&remote_payload, &rs)?;

    let (recv_cipher, send_cipher) = ss.split();
    Ok(NoiseHandshakeOutput {
        stream: NoiseStream::new(io, send_cipher, recv_cipher),
        remote_public_key,
        remote_peer_id,
    })
}

/// Decryption state machine for reading framed Noise transport messages.
pub struct NoiseReader<R> {
    inner: R,
    cipher: CipherState,
    len_buf: [u8; 2],
    len_read: usize,
    ct_buf: Vec<u8>,
    ct_target: usize,
    pt_buf: Vec<u8>,
    pt_pos: usize,
}

impl<R: AsyncRead + Unpin> NoiseReader<R> {
    fn new(inner: R, cipher: CipherState) -> Self {
        Self {
            inner,
            cipher,
            len_buf: [0u8; 2],
            len_read: 0,
            ct_buf: Vec::new(),
            ct_target: 0,
            pt_buf: Vec::new(),
            pt_pos: 0,
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for NoiseReader<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();

        loop {
            // Drain any buffered plaintext first.
            if this.pt_pos < this.pt_buf.len() {
                let avail = this.pt_buf.len() - this.pt_pos;
                let n = avail.min(buf.remaining());
                buf.put_slice(&this.pt_buf[this.pt_pos..this.pt_pos + n]);
                this.pt_pos += n;
                if this.pt_pos == this.pt_buf.len() {
                    this.pt_buf.clear();
                    this.pt_pos = 0;
                }
                return Poll::Ready(Ok(()));
            }

            // Read 2-byte big-endian frame length header if not yet complete.
            if this.ct_target == 0 {
                while this.len_read < 2 {
                    let mut rb = ReadBuf::new(&mut this.len_buf[this.len_read..]);
                    match Pin::new(&mut this.inner).poll_read(cx, &mut rb) {
                        Poll::Pending => return Poll::Pending,
                        Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                        Poll::Ready(Ok(())) => {
                            let got = rb.filled().len();
                            if got == 0 {
                                if this.len_read == 0 {
                                    return Poll::Ready(Ok(()));
                                }
                                return Poll::Ready(Err(io::Error::new(
                                    io::ErrorKind::UnexpectedEof,
                                    "EOF inside noise frame length",
                                )));
                            }
                            this.len_read += got;
                        }
                    }
                }
                let frame_len = u16::from_be_bytes(this.len_buf) as usize;
                this.len_read = 0;
                if frame_len == 0 {
                    continue;
                }
                this.ct_buf.clear();
                this.ct_buf.reserve(frame_len);
                this.ct_target = frame_len;
            }

            // Read full ciphertext frame.
            while this.ct_buf.len() < this.ct_target {
                let rem = this.ct_target - this.ct_buf.len();
                let mut tmp = [0u8; 4096];
                let to_read = rem.min(tmp.len());
                let mut rb = ReadBuf::new(&mut tmp[..to_read]);
                match Pin::new(&mut this.inner).poll_read(cx, &mut rb) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                    Poll::Ready(Ok(())) => {
                        let got = rb.filled().len();
                        if got == 0 {
                            return Poll::Ready(Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "EOF inside noise ciphertext frame",
                            )));
                        }
                        this.ct_buf.extend_from_slice(&tmp[..got]);
                    }
                }
            }

            let pt = this
                .cipher
                .decrypt_with_ad(&[], &this.ct_buf)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            this.ct_buf.clear();
            this.ct_target = 0;
            this.pt_buf = pt;
            this.pt_pos = 0;
        }
    }
}

/// Encryption state machine for writing framed Noise transport messages.
pub struct NoiseWriter<W> {
    inner: W,
    cipher: CipherState,
    write_buf: Vec<u8>,
    write_pos: usize,
}

impl<W: AsyncWrite + Unpin> NoiseWriter<W> {
    fn new(inner: W, cipher: CipherState) -> Self {
        Self {
            inner,
            cipher,
            write_buf: Vec::new(),
            write_pos: 0,
        }
    }

    fn poll_drain(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.write_pos < self.write_buf.len() {
            match Pin::new(&mut self.inner).poll_write(cx, &self.write_buf[self.write_pos..]) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "noise writer returned 0 bytes",
                    )));
                }
                Poll::Ready(Ok(n)) => {
                    self.write_pos += n;
                }
            }
        }
        self.write_buf.clear();
        self.write_pos = 0;
        Poll::Ready(Ok(()))
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for NoiseWriter<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();

        // Flush any pending encrypted frame first.
        if this.write_pos < this.write_buf.len() {
            match this.poll_drain(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(())) => {}
            }
        }

        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }

        let chunk_len = buf.len().min(MAX_NOISE_PLAINTEXT_LEN);
        let ct = this
            .cipher
            .encrypt_with_ad(&[], &buf[..chunk_len])
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;

        this.write_buf.clear();
        this.write_buf.reserve(2 + ct.len());
        this.write_buf
            .extend_from_slice(&(ct.len() as u16).to_be_bytes());
        this.write_buf.extend_from_slice(&ct);
        this.write_pos = 0;

        // Try draining immediately; even if Pending, the plaintext bytes are already sealed and
        // buffered in `write_buf`, so we report `Ok(chunk_len)` and subsequent writes/flushes drain it.
        if let Poll::Ready(Err(e)) = this.poll_drain(cx) {
            return Poll::Ready(Err(e));
        }
        Poll::Ready(Ok(chunk_len))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match this.poll_drain(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
            Poll::Ready(Ok(())) => {}
        }
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match this.poll_drain(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
            Poll::Ready(Ok(())) => {}
        }
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }
}

/// Bidirectional encrypted Noise transport stream supporting independent full-duplex split.
pub struct NoiseStream<S> {
    reader: NoiseReader<tokio::io::ReadHalf<S>>,
    writer: NoiseWriter<tokio::io::WriteHalf<S>>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> NoiseStream<S> {
    fn new(io: S, send_cipher: CipherState, recv_cipher: CipherState) -> Self {
        let (r, w) = tokio::io::split(io);
        Self {
            reader: NoiseReader::new(r, recv_cipher),
            writer: NoiseWriter::new(w, send_cipher),
        }
    }

    /// Splits into independent reader and writer halves for deadlock-free full-duplex Yamux.
    pub fn into_split(
        self,
    ) -> (
        NoiseReader<tokio::io::ReadHalf<S>>,
        NoiseWriter<tokio::io::WriteHalf<S>>,
    ) {
        (self.reader, self.writer)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for NoiseStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().reader).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for NoiseStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().writer).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().writer).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().writer).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Others choose what is looked at here, and it may be as long as a message.
    #[test]
    fn a_peer_id_is_as_long_as_it_says() {
        for (code, len, digest, good) in [
            (MULTIHASH_IDENTITY_CODE, 37, 37, true),
            (MULTIHASH_IDENTITY_CODE, 37, 36, false),
            (MULTIHASH_IDENTITY_CODE, 37, 38, false),
            // Goes on in the next byte.
            (MULTIHASH_IDENTITY_CODE, 0x80, 0x80, false),
            (MULTIHASH_SHA2_256_CODE, 32, 32, true),
            (MULTIHASH_SHA2_256_CODE, 32, 31, false),
            (MULTIHASH_SHA2_256_CODE, 32, 33, false),
            (MULTIHASH_SHA2_256_CODE, 31, 31, false),
            (0x7f, 32, 32, false),
        ] {
            let id = [&[code, len][..], &vec![0; digest]].concat();
            let is_good = ModernPeerId::from_bytes(&id).is_ok_and(|peer| peer.as_bytes() == id);
            assert_eq!(is_good, good, "{code:#04x}, {len}, {digest}");
        }
    }

    #[tokio::test]
    async fn noise_xx_secp256k1_and_ed25519_handshake_and_large_transport() {
        for (init_id, resp_id) in [
            (
                ModernIdentity::generate_secp256k1().unwrap(),
                ModernIdentity::generate_secp256k1().unwrap(),
            ),
            (
                ModernIdentity::generate_ed25519().unwrap(),
                ModernIdentity::generate_ed25519().unwrap(),
            ),
            (
                ModernIdentity::generate_secp256k1().unwrap(),
                ModernIdentity::generate_ed25519().unwrap(),
            ),
            (
                ModernIdentity::generate_ed25519().unwrap(),
                ModernIdentity::generate_secp256k1().unwrap(),
            ),
        ] {
            let expected_resp_pid = resp_id.peer_id();
            let expected_resp_pid_clone = expected_resp_pid.clone();
            let expected_init_pid = init_id.peer_id();
            let (a, b) = tokio::io::duplex(256 * 1024);

            let t_resp = tokio::spawn(async move { handshake_responder(b, &resp_id).await });
            let t_init = tokio::spawn(async move {
                handshake_initiator(a, &init_id, Some(&expected_resp_pid_clone)).await
            });

            let (r_out, i_out) = tokio::join!(t_resp, t_init);
            let mut resp = r_out.unwrap().unwrap();
            let mut init = i_out.unwrap().unwrap();
            assert_eq!(resp.remote_peer_id, expected_init_pid);
            assert_eq!(init.remote_peer_id, expected_resp_pid);

            // Transfer > 65519 bytes to test multi-frame Noise chunking & nonce increment.
            let payload: Vec<u8> = (0..150_000usize).map(|i| (i * 31 + 7) as u8).collect();
            let p_clone = payload.clone();
            let writer = tokio::spawn(async move {
                init.stream.write_all(&p_clone).await.unwrap();
                init.stream.flush().await.unwrap();
                init.stream.shutdown().await.unwrap();
            });
            let mut received = Vec::with_capacity(payload.len());
            resp.stream.read_to_end(&mut received).await.unwrap();
            writer.await.unwrap();
            assert_eq!(received, payload);
        }
    }

    #[test]
    fn reject_all_zero_x25519_shared_secret() {
        let kp = X25519Keypair::generate().unwrap();
        let zero_point = [0u8; 32];
        assert!(matches!(
            kp.dh(&zero_point),
            Err(NoiseError::InvalidDhOutput)
        ));
    }

    #[test]
    fn noise_rejects_tampered_identity_signature_and_canonicalizes_peer_id() {
        let id = ModernIdentity::generate_ed25519().unwrap();
        let static_pub = [0x5au8; 32];
        let mut payload = build_handshake_payload(&id, &static_pub);
        // Flip the final signature byte -> MUST reject with InvalidIdentitySignature.
        let last = payload.len() - 1;
        payload[last] ^= 0x01;
        assert!(matches!(
            verify_handshake_payload(&payload, &static_pub),
            Err(NoiseError::InvalidIdentitySignature)
        ));

        // Non-canonical key protobuf (reordered fields + trailing unknown varint field) must
        // STILL produce the exact canonical PeerId matching `id.peer_id()`.
        let mut sig_msg = Vec::with_capacity(STATIC_KEY_SIG_PREFIX.len() + 32);
        sig_msg.extend_from_slice(STATIC_KEY_SIG_PREFIX);
        sig_msg.extend_from_slice(&static_pub);
        let sig = id.sign(&sig_msg);
        let raw_pk = match id.public_key() {
            ModernPublicKey::Ed25519(b) => b.to_vec(),
            ModernPublicKey::Secp256k1(b) => b.to_vec(),
        };
        // Field 2 (data) BEFORE Field 1 (type=1 Ed25519) plus unknown Field 99.
        let mut non_canon_key_pb = Vec::new();
        encode_bytes_field(2, &raw_pk, &mut non_canon_key_pb);
        encode_u64_field(1, 1, &mut non_canon_key_pb);
        encode_u64_field(99, 7, &mut non_canon_key_pb);
        assert_ne!(non_canon_key_pb, id.public_key().encode_protobuf());

        let mut non_canon_payload = Vec::new();
        encode_bytes_field(1, &non_canon_key_pb, &mut non_canon_payload);
        encode_bytes_field(2, &sig, &mut non_canon_payload);
        let (_, derived_pid) = verify_handshake_payload(&non_canon_payload, &static_pub).unwrap();
        assert_eq!(derived_pid, id.peer_id());
    }

    #[tokio::test]
    async fn noise_dial_rejects_mismatched_expected_peer_id() {
        let init_id = ModernIdentity::generate_secp256k1().unwrap();
        let resp_id = ModernIdentity::generate_secp256k1().unwrap();
        let wrong_peer_id = ModernIdentity::generate_ed25519().unwrap().peer_id();
        let (a, b) = tokio::io::duplex(64 * 1024);

        let t_resp = tokio::spawn(async move { handshake_responder(b, &resp_id).await });
        let t_init =
            tokio::spawn(
                async move { handshake_initiator(a, &init_id, Some(&wrong_peer_id)).await },
            );

        let (_, i_out) = tokio::join!(t_resp, t_init);
        assert!(matches!(
            i_out.unwrap(),
            Err(NoiseError::PeerIdMismatch { .. })
        ));
    }
}
