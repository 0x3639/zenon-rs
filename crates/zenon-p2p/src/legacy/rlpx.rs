//! RLPx v4 encryption handshake (`ECIES_AES128_SHA256`), AES-256-CTR + FIPS-202 `Sha3_256`
//! authenticated framing, and protocol handshake (`p2p/legacy/rlpx.go`).

use std::fmt;
use std::io;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use aes::cipher::{BlockEncrypt, KeyInit, KeyIvInit, StreamCipher};
use aes::{Aes128, Aes256};
use ctr::Ctr128BE;
use hmac::{Hmac, Mac};
use k256::ecdh::diffie_hellman;
use k256::ecdsa::{SigningKey, VerifyingKey};
use k256::EncodedPoint;
use sha2::{Digest as Sha2Digest, Sha256};
use sha3::Sha3_256;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex;

use zenon_common::cancel::CancellationToken;
use zenon_common::crypto::{fill_random_bytes, keccak256, secp256k1_recover_pubkey};
use zenon_common::sync::Mutex as SyncMutex;

use super::peer::{ProtoHandshake, BASE_PROTOCOL_MAX_MSG_SIZE, DISC_MSG, HANDSHAKE_MSG};
use super::server::{Transport, FRAME_READ_TIMEOUT, FRAME_WRITE_TIMEOUT};
use crate::config::generate_key;
use crate::discover::{privkey_id, sign_hash, Node, NodeId};
use crate::message::{BoxFuture, Msg, MsgReadWriter, MsgReader, MsgWriter, RlpDecode, RlpEncode};
use crate::peer_error::{decode_disc_reason_lenient, encode_disc_reason, DiscReason, P2pError};

pub const MAX_UINT24: u32 = 0x00ff_ffff;

/// Largest payload of a message (10 MiB).
pub const MAX_MESSAGE_SIZE: u32 = 10 * 1024 * 1024;
/// Steady-state frame bound: 10 MiB payload + up to 9-byte RLP message code.
pub const MAX_FRAME_SIZE: u32 = MAX_MESSAGE_SIZE + 9;
/// Handshake-phase frame bound: 2 KiB payload + up to 9-byte RLP message code (issue #108).
pub const HANDSHAKE_FRAME_SIZE: u32 = BASE_PROTOCOL_MAX_MSG_SIZE + 9;

/// Memory for a frame's body before any of it has arrived.
const FIRST_READ: usize = 64 * 1024;

pub const SSK_LEN: usize = 16;
pub const SIG_LEN: usize = 65;
pub const PUB_LEN: usize = 64;
pub const SHA_LEN: usize = 32;

pub const AUTH_MSG_LEN: usize = SIG_LEN + SHA_LEN + PUB_LEN + SHA_LEN + 1; // 194
pub const AUTH_RESP_LEN: usize = PUB_LEN + SHA_LEN + 1; // 97

pub const ECIES_BYTES: usize = 65 + 16 + 32; // 113
pub const ENC_AUTH_MSG_LEN: usize = AUTH_MSG_LEN + ECIES_BYTES; // 307
pub const ENC_AUTH_RESP_LEN: usize = AUTH_RESP_LEN + ECIES_BYTES; // 210

pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
pub const DISC_WRITE_TIMEOUT: Duration = Duration::from_millis(200);

const ZERO_HEADER: [u8; 3] = [0xC2, 0x80, 0x80];
const ZERO16: [u8; 16] = [0u8; 16];

/// Error returned when an ECIES public key is invalid, off-curve, identity, or non-canonical.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrInvalidPublicKey;

impl fmt::Display for ErrInvalidPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ecies: invalid public key")
    }
}

impl std::error::Error for ErrInvalidPublicKey {}

// ---------------------------------------------------------------------------
// ECIES_AES128_SHA256 (go-ethereum/crypto/ecies)
// ---------------------------------------------------------------------------

/// Computes a 32-byte big-endian secp256k1 ECDH shared secret (`X(d * Q)`).
pub fn ecdh_shared(prv: &SigningKey, pub_key: &VerifyingKey) -> [u8; 32] {
    let secret = diffie_hellman(prv.as_nonzero_scalar(), pub_key.as_affine());
    let mut out = [0u8; 32];
    out.copy_from_slice(&secret.raw_secret_bytes()[..]);
    out
}

/// Validates a raw 64- or 65-byte uncompressed public key and computes ECDH (`GenerateShared`).
///
/// Strictly rejects off-curve points, `(0, 0)`, and non-canonical coordinates `>= P`.
pub fn ecies_generate_shared_raw(
    prv: &SigningKey,
    pub_bytes: &[u8],
) -> Result<[u8; 32], ErrInvalidPublicKey> {
    let pub_key = parse_uncompressed_pubkey(pub_bytes)?;
    Ok(ecdh_shared(prv, &pub_key))
}

fn parse_uncompressed_pubkey(pub_bytes: &[u8]) -> Result<VerifyingKey, ErrInvalidPublicKey> {
    let mut buf = [0u8; 65];
    match pub_bytes.len() {
        64 => {
            buf[0] = 0x04;
            buf[1..].copy_from_slice(pub_bytes);
        }
        65 => {
            if pub_bytes[0] != 0x04 {
                return Err(ErrInvalidPublicKey);
            }
            buf.copy_from_slice(pub_bytes);
        }
        _ => return Err(ErrInvalidPublicKey),
    }
    let ep = EncodedPoint::from_bytes(buf).map_err(|_| ErrInvalidPublicKey)?;
    VerifyingKey::from_encoded_point(&ep).map_err(|_| ErrInvalidPublicKey)
}

fn concat_kdf_sha256_32(z: &[u8; 32], s1: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(1u32.to_be_bytes());
    h.update(z);
    h.update(s1);
    let digest = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Encrypts `plaintext` with `ECIES_AES128_SHA256` (`go-ethereum/crypto/ecies.Encrypt`).
pub fn ecies_encrypt(
    pub_key: &VerifyingKey,
    plaintext: &[u8],
    s1: &[u8],
    s2: &[u8],
) -> Result<Vec<u8>, P2pError> {
    let eph = generate_key();
    let z = ecdh_shared(&eph, pub_key);
    let k = concat_kdf_sha256_32(&z, s1);
    let ke = &k[..16];
    let km = Sha256::digest(&k[16..32]);

    let mut iv = [0u8; 16];
    fill_random_bytes(&mut iv).map_err(|e| P2pError::other(format!("os rng failed: {e}")))?;

    let mut em = Vec::with_capacity(16 + plaintext.len());
    em.extend_from_slice(&iv);
    em.extend_from_slice(plaintext);

    let mut cipher = Ctr128BE::<Aes128>::new_from_slices(ke, &iv)
        .map_err(|e| P2pError::other(format!("aes-128-ctr init failed: {e}")))?;
    cipher.apply_keystream(&mut em[16..]);

    let mut mac = <Hmac<Sha256> as hmac::Mac>::new_from_slice(&km)
        .map_err(|e| P2pError::other(format!("hmac init failed: {e}")))?;
    mac.update(&em);
    mac.update(s2);
    let tag = mac.finalize().into_bytes();

    let eph_pub = eph.verifying_key().to_encoded_point(false);
    let mut out = Vec::with_capacity(65 + em.len() + 32);
    out.extend_from_slice(eph_pub.as_bytes());
    out.extend_from_slice(&em);
    out.extend_from_slice(&tag);
    Ok(out)
}

/// Decrypts an `ECIES_AES128_SHA256` ciphertext (`p2p/legacy.Decrypt`).
pub fn decrypt(prv: &SigningKey, ct: &[u8]) -> Result<Vec<u8>, P2pError> {
    ecies_decrypt(prv, ct, &[], &[])
}

/// Decrypts an `ECIES_AES128_SHA256` ciphertext with optional shared info `s1`, `s2`.
pub fn ecies_decrypt(
    prv: &SigningKey,
    ct: &[u8],
    s1: &[u8],
    s2: &[u8],
) -> Result<Vec<u8>, P2pError> {
    if ct.is_empty() || ct[0] != 0x04 {
        return Err(P2pError::other(ErrInvalidPublicKey.to_string()));
    }
    if ct.len() < ECIES_BYTES {
        return Err(P2pError::other("ecies: invalid message"));
    }
    let eph_pub =
        parse_uncompressed_pubkey(&ct[..65]).map_err(|e| P2pError::other(e.to_string()))?;

    let z = ecdh_shared(prv, &eph_pub);
    let k = concat_kdf_sha256_32(&z, s1);
    let ke = &k[..16];
    let km = Sha256::digest(&k[16..32]);

    let em = &ct[65..ct.len() - 32];
    let tag = &ct[ct.len() - 32..];

    let mut mac = <Hmac<Sha256> as hmac::Mac>::new_from_slice(&km)
        .map_err(|e| P2pError::other(format!("hmac init failed: {e}")))?;
    mac.update(em);
    mac.update(s2);
    mac.verify_slice(tag)
        .map_err(|_| P2pError::other("ecies: invalid message"))?;

    let iv = &em[..16];
    let mut pt = em[16..].to_vec();
    let mut cipher = Ctr128BE::<Aes128>::new_from_slices(ke, iv)
        .map_err(|e| P2pError::other(format!("aes-128-ctr init failed: {e}")))?;
    cipher.apply_keystream(&mut pt);
    Ok(pt)
}

/// Imports a 64- or 65-byte uncompressed secp256k1 public key (`legacy.importPublicKey`).
pub fn import_public_key(pub_key: &[u8]) -> Result<VerifyingKey, P2pError> {
    match pub_key.len() {
        64 | 65 => parse_uncompressed_pubkey(pub_key)
            .map_err(|_| P2pError::other("invalid public key: not a point on the curve")),
        n => Err(P2pError::other(format!(
            "invalid public key length {n} (expect 64/65)"
        ))),
    }
}

fn export_pubkey_64(pub_key: &VerifyingKey) -> [u8; 64] {
    let ep = pub_key.to_encoded_point(false);
    let mut out = [0u8; 64];
    out.copy_from_slice(&ep.as_bytes()[1..65]);
    out
}

fn xor32(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = a[i] ^ b[i];
    }
    out
}

// ---------------------------------------------------------------------------
// RLPx Encryption Handshake
// ---------------------------------------------------------------------------

/// Session secrets negotiated during the RLPx encryption handshake (`legacy.secrets`).
#[derive(Clone)]
pub struct Secrets {
    pub remote_id: NodeId,
    pub aes: [u8; 32],
    pub mac: [u8; 32],
    pub egress_mac: Sha3_256,
    pub ingress_mac: Sha3_256,
    pub token: [u8; 32],
}

pub(crate) struct EncHandshake {
    initiator: bool,
    remote_id: NodeId,
    remote_pub: VerifyingKey,
    init_nonce: [u8; 32],
    resp_nonce: [u8; 32],
    random_priv_key: SigningKey,
    remote_random_pub: Option<VerifyingKey>,
}

impl EncHandshake {
    fn new_initiator(remote_id: NodeId) -> Result<Self, P2pError> {
        let mut init_nonce = [0u8; 32];
        fill_random_bytes(&mut init_nonce)
            .map_err(|e| P2pError::other(format!("os rng failed: {e}")))?;
        let random_priv_key = generate_key();
        let remote_pub = remote_id
            .pubkey()
            .map_err(|e| P2pError::other(format!("bad remoteID: {e}")))?;
        Ok(Self {
            initiator: true,
            remote_id,
            remote_pub,
            init_nonce,
            resp_nonce: [0u8; 32],
            random_priv_key,
            remote_random_pub: None,
        })
    }

    fn auth_msg(&self, prv: &SigningKey, token: Option<&[u8; 32]>) -> Result<Vec<u8>, P2pError> {
        let (tok, token_flag) = match token {
            Some(t) => (*t, 0x01u8),
            None => (ecdh_shared(prv, &self.remote_pub), 0x00u8),
        };
        let signed = xor32(&tok, &self.init_nonce);
        let sig = sign_hash(&signed, &self.random_priv_key)?;

        let mut msg = vec![0u8; AUTH_MSG_LEN];
        let mut off = 0;
        msg[off..off + SIG_LEN].copy_from_slice(&sig);
        off += SIG_LEN;
        let rand_pub = export_pubkey_64(self.random_priv_key.verifying_key());
        msg[off..off + SHA_LEN].copy_from_slice(&keccak256(&[&rand_pub]));
        off += SHA_LEN;
        msg[off..off + PUB_LEN].copy_from_slice(&export_pubkey_64(prv.verifying_key()));
        off += PUB_LEN;
        msg[off..off + SHA_LEN].copy_from_slice(&self.init_nonce);
        off += SHA_LEN;
        msg[off] = token_flag;

        ecies_encrypt(&self.remote_pub, &msg, &[], &[])
    }

    fn decode_auth_resp(&mut self, auth_resp: &[u8], prv: &SigningKey) -> Result<(), P2pError> {
        let msg = decrypt(prv, auth_resp)
            .map_err(|e| P2pError::other(format!("could not decrypt auth response ({e})")))?;
        if msg.len() != AUTH_RESP_LEN {
            return Err(P2pError::other("wrong auth response length"));
        }
        self.resp_nonce
            .copy_from_slice(&msg[PUB_LEN..PUB_LEN + SHA_LEN]);
        self.remote_random_pub = Some(import_public_key(&msg[..PUB_LEN])?);
        Ok(())
    }

    fn auth_resp(&self, token: Option<&[u8; 32]>) -> Result<Vec<u8>, P2pError> {
        let mut resp = vec![0u8; AUTH_RESP_LEN];
        resp[..PUB_LEN].copy_from_slice(&export_pubkey_64(self.random_priv_key.verifying_key()));
        resp[PUB_LEN..PUB_LEN + SHA_LEN].copy_from_slice(&self.resp_nonce);
        resp[PUB_LEN + SHA_LEN] = u8::from(token.is_some());
        ecies_encrypt(&self.remote_pub, &resp, &[], &[])
    }

    fn secrets(&self, auth: &[u8], auth_resp: &[u8]) -> Result<Secrets, P2pError> {
        let remote_rand = self
            .remote_random_pub
            .ok_or_else(|| P2pError::other("missing remote random public key"))?;
        let ecdhe_secret = ecdh_shared(&self.random_priv_key, &remote_rand);

        let nonce_hash = keccak256(&[&self.resp_nonce, &self.init_nonce]);
        let shared_secret = keccak256(&[&ecdhe_secret, &nonce_hash]);
        let aes_secret = keccak256(&[&ecdhe_secret, &shared_secret]);
        let mac_secret = keccak256(&[&ecdhe_secret, &aes_secret]);
        let token = keccak256(&[&shared_secret]);

        // FIPS-202 Sha3_256 (matching Go's `sha3.New256()`, NOT legacy Keccak256!).
        let mut mac1 = Sha3_256::new();
        mac1.update(xor32(&mac_secret, &self.resp_nonce));
        mac1.update(auth);

        let mut mac2 = Sha3_256::new();
        mac2.update(xor32(&mac_secret, &self.init_nonce));
        mac2.update(auth_resp);

        let (egress_mac, ingress_mac) = if self.initiator {
            (mac1, mac2)
        } else {
            (mac2, mac1)
        };

        Ok(Secrets {
            remote_id: self.remote_id,
            aes: aes_secret,
            mac: mac_secret,
            egress_mac,
            ingress_mac,
            token,
        })
    }
}

pub(crate) fn decode_auth_msg(
    prv: &SigningKey,
    token: Option<&[u8; 32]>,
    auth: &[u8],
) -> Result<EncHandshake, P2pError> {
    let random_priv_key = generate_key();
    let mut resp_nonce = [0u8; 32];
    fill_random_bytes(&mut resp_nonce)
        .map_err(|e| P2pError::other(format!("os rng failed: {e}")))?;

    let msg = decrypt(prv, auth)
        .map_err(|e| P2pError::other(format!("could not decrypt auth message ({e})")))?;
    if msg.len() != AUTH_MSG_LEN {
        return Err(P2pError::other("wrong auth message length"));
    }

    let mut init_nonce = [0u8; 32];
    init_nonce.copy_from_slice(&msg[AUTH_MSG_LEN - SHA_LEN - 1..AUTH_MSG_LEN - 1]);

    let mut remote_id_bytes = [0u8; 64];
    remote_id_bytes.copy_from_slice(&msg[SIG_LEN + SHA_LEN..SIG_LEN + SHA_LEN + PUB_LEN]);
    let remote_id = NodeId(remote_id_bytes);
    let remote_pub = remote_id
        .pubkey()
        .map_err(|e| P2pError::other(format!("bad remoteID: {e}")))?;

    let tok = match token {
        Some(t) => *t,
        None => ecdh_shared(prv, &remote_pub),
    };
    let signed_msg = xor32(&tok, &init_nonce);
    let recovered = secp256k1_recover_pubkey(&signed_msg, &msg[..SIG_LEN])
        .map_err(|e| P2pError::other(format!("auth sig recovery failed: {e}")))?;
    let remote_random_pub = import_public_key(&recovered)?;
    // Any signature recovers some key. That it is the initiator's, only its hash tells.
    let key_hash = &msg[SIG_LEN..SIG_LEN + SHA_LEN];
    if !ct_eq(&keccak256(&[&recovered[1..]]), key_hash) {
        return Err(P2pError::other("initiator ephemeral key hash mismatch"));
    }

    Ok(EncHandshake {
        initiator: false,
        remote_id,
        remote_pub,
        init_nonce,
        resp_nonce,
        random_priv_key,
        remote_random_pub: Some(remote_random_pub),
    })
}

/// Derives initiator [`Secrets`] from a captured RLPx handshake transcript using fixed
/// ephemeral key and nonce (for deterministic differential parity tests against Go vectors).
#[doc(hidden)]
pub fn derive_initiator_secrets_from_transcript(
    init_static: &SigningKey,
    resp_id: NodeId,
    init_eph: &SigningKey,
    init_nonce: [u8; 32],
    auth_packet: &[u8],
    auth_resp_packet: &[u8],
) -> Result<Secrets, P2pError> {
    let remote_pub = resp_id
        .pubkey()
        .map_err(|e| P2pError::other(format!("bad remoteID: {e}")))?;
    let mut h = EncHandshake {
        initiator: true,
        remote_id: resp_id,
        remote_pub,
        init_nonce,
        resp_nonce: [0u8; 32],
        random_priv_key: init_eph.clone(),
        remote_random_pub: None,
    };
    h.decode_auth_resp(auth_resp_packet, init_static)?;
    h.secrets(auth_packet, auth_resp_packet)
}

/// Derives responder [`Secrets`] from a captured RLPx handshake transcript using fixed
/// ephemeral key and nonce (for deterministic differential parity tests against Go vectors).
#[doc(hidden)]
pub fn derive_responder_secrets_from_transcript(
    resp_static: &SigningKey,
    resp_eph: &SigningKey,
    resp_nonce: [u8; 32],
    auth_packet: &[u8],
    auth_resp_packet: &[u8],
) -> Result<Secrets, P2pError> {
    let mut h = decode_auth_msg(resp_static, None, auth_packet)?;
    h.random_priv_key = resp_eph.clone();
    h.resp_nonce = resp_nonce;
    h.secrets(auth_packet, auth_resp_packet)
}

/// Runs the initiator side of the RLPx encryption handshake over an async stream.
pub async fn initiator_enc_handshake<R, W>(
    reader: &mut R,
    writer: &mut W,
    prv: &SigningKey,
    remote_id: NodeId,
    token: Option<&[u8; 32]>,
) -> Result<Secrets, P2pError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut h = EncHandshake::new_initiator(remote_id)?;
    let auth = h.auth_msg(prv, token)?;
    writer.write_all(&auth).await?;
    writer.flush().await?;

    let mut resp = vec![0u8; ENC_AUTH_RESP_LEN];
    reader.read_exact(&mut resp).await?;
    h.decode_auth_resp(&resp, prv)?;
    h.secrets(&auth, &resp)
}

/// Runs the receiver side of the RLPx encryption handshake over an async stream.
pub async fn receiver_enc_handshake<R, W>(
    reader: &mut R,
    writer: &mut W,
    prv: &SigningKey,
    token: Option<&[u8; 32]>,
) -> Result<Secrets, P2pError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut auth = vec![0u8; ENC_AUTH_MSG_LEN];
    reader.read_exact(&mut auth).await?;
    let h = decode_auth_msg(prv, token, &auth)?;
    let resp = h.auth_resp(token)?;
    writer.write_all(&resp).await?;
    writer.flush().await?;
    h.secrets(&auth, &resp)
}

// ---------------------------------------------------------------------------
// RLPx Frame Reader / Writer (AES-256-CTR + FIPS-202 Sha3_256 MAC)
// ---------------------------------------------------------------------------

fn update_mac(mac: &mut Sha3_256, block: &Aes256, seed: &[u8]) -> [u8; 16] {
    let cur = mac.clone().finalize();
    let mut raw = [0u8; 16];
    raw.copy_from_slice(&cur[..16]);
    let mut aesbuf = aes::Block::from(raw);
    block.encrypt_block(&mut aesbuf);
    for i in 0..16 {
        aesbuf[i] ^= seed[i];
    }
    mac.update(&aesbuf[..]);
    let sum = mac.clone().finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&sum[..16]);
    out
}

/// Compares in a time that depends on the lengths only.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let diff = a.iter().zip(b).fold(0, |diff, (a, b)| diff | (a ^ b));
    a.len() == b.len() && diff == 0
}

#[inline]
pub(crate) fn read_int24(b: &[u8]) -> u32 {
    u32::from(b[2]) | (u32::from(b[1]) << 8) | (u32::from(b[0]) << 16)
}

#[inline]
pub(crate) fn put_int24(v: u32, b: &mut [u8]) {
    b[0] = (v >> 16) as u8;
    b[1] = (v >> 8) as u8;
    b[2] = v as u8;
}

/// Authenticated RLPx frame writer (`enc`, `egress_mac`, `mac_cipher`).
pub struct RlpxFrameWriter<W> {
    writer: W,
    enc: Ctr128BE<Aes256>,
    mac_cipher: Aes256,
    egress_mac: Sha3_256,
    max_frame_size: Arc<AtomicU32>,
}

/// Authenticated RLPx frame reader (`dec`, `ingress_mac`, `mac_cipher`).
pub struct RlpxFrameReader<R> {
    reader: R,
    dec: Ctr128BE<Aes256>,
    mac_cipher: Aes256,
    ingress_mac: Sha3_256,
    max_frame_size: Arc<AtomicU32>,
}

impl<W: AsyncWrite + Unpin> RlpxFrameWriter<W> {
    pub async fn write_msg(&mut self, mut msg: Msg) -> Result<(), P2pError> {
        let mut ptype = Vec::with_capacity(msg.code.rlp_length());
        msg.code.rlp_encode(&mut ptype);

        // Compute frame size in u64 to prevent overflow (issue #108).
        let fsize64 = (ptype.len() as u64) + u64::from(msg.size);
        if fsize64 > u64::from(MAX_UINT24) {
            return Err(P2pError::other("message size overflows uint24"));
        }
        let limit = self.max_frame_size.load(Ordering::Acquire);
        if fsize64 > u64::from(limit) {
            return Err(P2pError::other(format!(
                "frame size {fsize64} exceeds limit {limit}"
            )));
        }
        let fsize = fsize64 as u32;

        // Build padded plaintext body: ptype || payload || zero_pad.
        let payload = msg.read_all();
        let pad_len = match (fsize as usize) % 16 {
            0 => 0,
            rem => 16 - rem,
        };
        let body_len = ptype.len() + payload.len() + pad_len;

        // Coalesce encrypted header (32B) || encrypted padded body || frame MAC (16B)
        // into one contiguous buffer so TCP sends a single write syscall without Nagle splits.
        let mut out = Vec::with_capacity(32 + body_len + 16);

        // Encrypt 32-byte header (16B encrypted header || 16B header MAC).
        let mut headbuf = [0u8; 32];
        put_int24(fsize, &mut headbuf);
        headbuf[3..6].copy_from_slice(&ZERO_HEADER);
        self.enc.apply_keystream(&mut headbuf[..16]);

        let h_mac = update_mac(&mut self.egress_mac, &self.mac_cipher, &headbuf[..16]);
        headbuf[16..32].copy_from_slice(&h_mac);
        out.extend_from_slice(&headbuf);

        // Append body, encrypt in place, and update egress MAC.
        let body_start = out.len();
        out.extend_from_slice(&ptype);
        out.extend_from_slice(&payload);
        if pad_len > 0 {
            out.extend_from_slice(&ZERO16[..pad_len]);
        }
        let body = &mut out[body_start..body_start + body_len];
        self.enc.apply_keystream(body);
        self.egress_mac.update(body);

        // Compute and append 16-byte frame MAC.
        let fmacseed = self.egress_mac.clone().finalize();
        let fmac = update_mac(&mut self.egress_mac, &self.mac_cipher, &fmacseed[..]);
        out.extend_from_slice(&fmac);

        self.writer.write_all(&out).await?;
        self.writer.flush().await?;
        Ok(())
    }

    pub async fn shutdown(&mut self) {
        let _ = self.writer.shutdown().await;
    }

    /// Returns a snapshot of the current FIPS-202 `Sha3_256` egress MAC digest without
    /// mutating the running hasher state.
    pub fn egress_mac_digest(&self) -> [u8; 32] {
        self.egress_mac.clone().finalize().into()
    }

    #[cfg(test)]
    pub(crate) async fn write_raw_header(&mut self, fsize: u32) -> Result<(), P2pError> {
        let mut headbuf = [0u8; 32];
        put_int24(fsize, &mut headbuf);
        headbuf[3..6].copy_from_slice(&ZERO_HEADER);
        self.enc.apply_keystream(&mut headbuf[..16]);
        let h_mac = update_mac(&mut self.egress_mac, &self.mac_cipher, &headbuf[..16]);
        headbuf[16..32].copy_from_slice(&h_mac);
        self.writer.write_all(&headbuf).await?;
        self.writer.flush().await?;
        Ok(())
    }
}

/// Reads `len` bytes, which is what the other side claims to send. The memory for them grows with
/// what arrives.
async fn read_claimed<R: AsyncRead + Unpin>(reader: &mut R, len: usize) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    while buf.len() < len {
        let arrived = buf.len();
        let end = (2 * arrived).max(FIRST_READ).min(len);
        buf.reserve_exact(end - arrived);
        buf.resize(end, 0);
        reader.read_exact(&mut buf[arrived..]).await?;
    }
    Ok(buf)
}

impl<R: AsyncRead + Unpin> RlpxFrameReader<R> {
    pub async fn read_msg(&mut self) -> Result<Msg, P2pError> {
        let mut headbuf = [0u8; 32];
        self.reader.read_exact(&mut headbuf).await?;

        // Verify header MAC BEFORE checking frame size.
        let should_mac = update_mac(&mut self.ingress_mac, &self.mac_cipher, &headbuf[..16]);
        if !ct_eq(&should_mac, &headbuf[16..32]) {
            return Err(P2pError::other("bad header MAC"));
        }

        self.dec.apply_keystream(&mut headbuf[..16]);
        let fsize = read_int24(&headbuf);

        // Enforce frame bound BEFORE allocating/reading body (issue #108).
        let limit = self.max_frame_size.load(Ordering::Acquire);
        if fsize > limit {
            return Err(P2pError::other(format!(
                "frame size {fsize} exceeds limit {limit}"
            )));
        }

        let fsize = fsize as usize;
        let mut framebuf = read_claimed(&mut self.reader, fsize.next_multiple_of(16)).await?;

        // Read and validate frame MAC.
        self.ingress_mac.update(&framebuf);
        let fmacseed = self.ingress_mac.clone().finalize();
        let mut fmac_wire = [0u8; 16];
        self.reader.read_exact(&mut fmac_wire).await?;
        let should_fmac = update_mac(&mut self.ingress_mac, &self.mac_cipher, &fmacseed[..]);
        if !ct_eq(&should_fmac, &fmac_wire) {
            return Err(P2pError::other("bad frame MAC"));
        }

        self.dec.apply_keystream(&mut framebuf);

        framebuf.truncate(fsize);
        let mut content = framebuf.as_slice();
        let code = u64::rlp_decode(&mut content)?;
        let code_len = fsize - content.len();
        if content.len() > MAX_MESSAGE_SIZE as usize {
            return Err(P2pError::MsgTooLarge);
        }
        // The payload stays in the buffer, which may be large.
        framebuf.drain(..code_len);
        let payload = framebuf;
        Ok(Msg {
            code,
            size: payload.len() as u32,
            payload: crate::message::MsgPayload::from_bytes(payload),
            received_at: SystemTime::now(),
        })
    }
}

/// Splits an async stream into authenticated RLPx frame reader & writer sharing an atomic
/// `max_frame_size` starting at [`HANDSHAKE_FRAME_SIZE`].
pub fn split_rlpx_frame_rw<R, W>(
    reader: R,
    writer: W,
    secrets: Secrets,
) -> (RlpxFrameReader<R>, RlpxFrameWriter<W>, Arc<AtomicU32>) {
    let mac_cipher_r = Aes256::new_from_slice(&secrets.mac).expect("32-byte MAC key");
    let mac_cipher_w = Aes256::new_from_slice(&secrets.mac).expect("32-byte MAC key");
    let enc = Ctr128BE::<Aes256>::new_from_slices(&secrets.aes, &ZERO16).expect("32-byte AES key");
    let dec = Ctr128BE::<Aes256>::new_from_slices(&secrets.aes, &ZERO16).expect("32-byte AES key");
    let max_frame_size = Arc::new(AtomicU32::new(HANDSHAKE_FRAME_SIZE));
    (
        RlpxFrameReader {
            reader,
            dec,
            mac_cipher: mac_cipher_r,
            ingress_mac: secrets.ingress_mac,
            max_frame_size: Arc::clone(&max_frame_size),
        },
        RlpxFrameWriter {
            writer,
            enc,
            mac_cipher: mac_cipher_w,
            egress_mac: secrets.egress_mac,
            max_frame_size: Arc::clone(&max_frame_size),
        },
        max_frame_size,
    )
}

// ---------------------------------------------------------------------------
// RLPx Transport (split read/write tokio::sync::Mutex + handshake + deadlines)
// ---------------------------------------------------------------------------

enum ReadState<R> {
    Raw(R),
    Framed(Box<RlpxFrameReader<R>>),
    Closed,
}

enum WriteState<W> {
    Raw(W),
    Framed(Box<RlpxFrameWriter<W>>),
    Closed,
}

/// Production RLPx v4 transport wrapping a split async stream (`OWNERSHIP.tsv` row 37, `legacy.rlpx`).
pub struct Rlpx<R, W> {
    reader: Mutex<ReadState<R>>,
    writer: Mutex<WriteState<W>>,
    max_frame_size: SyncMutex<Option<Arc<AtomicU32>>>,
    /// Shared deadline covering both encryption and protocol handshakes, matching Go
    /// `newRLPX`'s single `fd.SetDeadline(time.Now().Add(handshakeTimeout))`.
    handshake_deadline: Instant,
    closed: CancellationToken,
}

impl<R, W> Rlpx<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    pub fn new(reader: R, writer: W) -> Arc<Self> {
        Self::with_handshake_deadline(reader, writer, Instant::now() + HANDSHAKE_TIMEOUT)
    }

    /// Both handshakes have to end by `deadline`.
    pub(crate) fn with_handshake_deadline(reader: R, writer: W, deadline: Instant) -> Arc<Self> {
        Arc::new(Self {
            reader: Mutex::new(ReadState::Raw(reader)),
            writer: Mutex::new(WriteState::Raw(writer)),
            max_frame_size: SyncMutex::new(None),
            handshake_deadline: deadline,
            closed: CancellationToken::new(),
        })
    }

    async fn read_msg_raw(&self) -> Result<Msg, P2pError> {
        let mut rg = self.reader.lock().await;
        let res = match &mut *rg {
            ReadState::Framed(fr) => tokio::select! {
                biased;
                _ = self.closed.cancelled() => Err(P2pError::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF"))),
                res = fr.read_msg() => res,
            },
            _ => Err(P2pError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF",
            ))),
        };
        if self.closed.is_cancelled() {
            *rg = ReadState::Closed;
        }
        res
    }

    async fn write_msg_raw(&self, msg: Msg) -> Result<(), P2pError> {
        let closed = || {
            P2pError::Io(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "transport closed",
            ))
        };
        let mut wg = self.writer.lock().await;
        let res = match &mut *wg {
            WriteState::Framed(fw) => tokio::select! {
                biased;
                _ = self.closed.cancelled() => Err(closed()),
                res = fw.write_msg(msg) => res,
            },
            _ => Err(closed()),
        };
        if self.closed.is_cancelled() {
            *wg = WriteState::Closed;
        }
        res
    }

    /// How long closing may take. Until the peer is admitted, not longer than the handshakes.
    fn close_deadline(&self) -> Instant {
        let deadline = Instant::now() + DISC_WRITE_TIMEOUT;
        let limit = self.max_frame_size.lock();
        match limit.as_ref().map(|limit| limit.load(Ordering::Acquire)) {
            Some(MAX_FRAME_SIZE) => deadline,
            _ => deadline.min(self.handshake_deadline),
        }
    }

    /// Sends the reason, if there is one, and ends the outgoing half.
    async fn say_goodbye(state: &mut WriteState<W>, reason: Option<DiscReason>) {
        match (state, reason) {
            (WriteState::Framed(fw), Some(reason)) => {
                let payload = encode_disc_reason(reason);
                let _ = fw.write_msg(Msg::from_bytes(DISC_MSG, payload)).await;
                fw.shutdown().await;
            }
            (WriteState::Framed(fw), None) => fw.shutdown().await,
            (WriteState::Raw(w), _) => {
                let _ = w.shutdown().await;
            }
            (WriteState::Closed, _) => {}
        }
    }
}

/// Reads the remote side's hello. The error is the reason to give it, if there is one.
pub async fn read_protocol_handshake<R: MsgReader + ?Sized>(
    rw: &R,
    our: &ProtoHandshake,
) -> Result<ProtoHandshake, P2pError> {
    let mut msg = rw.read_msg().await?;
    if msg.code == DISC_MSG {
        let reason = decode_disc_reason_lenient(&msg.read_all());
        return Err(P2pError::RemoteDisc(reason));
    }
    let payload = msg.read_all();
    let mut rest = payload.as_slice();
    let hs = match ProtoHandshake::rlp_decode(&mut rest) {
        Ok(hs) if msg.code == HANDSHAKE_MSG && rest.is_empty() => hs,
        _ => return Err(P2pError::Disc(DiscReason::PROTOCOL_ERROR)),
    };
    if hs.version != our.version {
        return Err(P2pError::Disc(DiscReason::INCOMPATIBLE_VERSION));
    }
    Ok(hs)
}

impl<R, W> MsgReader for Rlpx<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
        Box::pin(async move {
            tokio::time::timeout(FRAME_READ_TIMEOUT, self.read_msg_raw())
                .await
                .map_err(|_| {
                    P2pError::Io(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "frame read timeout",
                    ))
                })?
        })
    }
}

impl<R, W> MsgWriter for Rlpx<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    fn write_msg(&self, msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move {
            if msg.size > MAX_MESSAGE_SIZE {
                return Err(P2pError::MsgTooLarge);
            }
            tokio::time::timeout(FRAME_WRITE_TIMEOUT, self.write_msg_raw(msg))
                .await
                .map_err(|_| {
                    P2pError::Io(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "frame write timeout",
                    ))
                })?
        })
    }
}

impl<R, W> MsgReadWriter for Rlpx<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
}

impl<R, W> Transport for Rlpx<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    fn do_enc_handshake<'a>(
        &'a self,
        prv: &'a SigningKey,
        dial_dest: Option<&'a Node>,
    ) -> BoxFuture<'a, Result<NodeId, P2pError>> {
        Box::pin(async move {
            let mut rg = self.reader.lock().await;
            let mut wg = self.writer.lock().await;

            let raw_r = match std::mem::replace(&mut *rg, ReadState::Closed) {
                ReadState::Raw(r) => r,
                _ => return Err(P2pError::other("handshake on non-raw reader")),
            };
            let raw_w = match std::mem::replace(&mut *wg, WriteState::Closed) {
                WriteState::Raw(w) => w,
                _ => return Err(P2pError::other("handshake on non-raw writer")),
            };

            let mut r = raw_r;
            let mut w = raw_w;

            let rem = self
                .handshake_deadline
                .saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(P2pError::Io(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "encryption handshake timeout",
                )));
            }

            let sec_res = tokio::time::timeout(rem, async {
                match dial_dest {
                    Some(dest) => initiator_enc_handshake(&mut r, &mut w, prv, dest.id, None).await,
                    None => receiver_enc_handshake(&mut r, &mut w, prv, None).await,
                }
            })
            .await
            .map_err(|_| {
                P2pError::Io(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "encryption handshake timeout",
                ))
            })?;

            let sec = match sec_res {
                Ok(s) => s,
                Err(e) => return Err(e),
            };
            let remote_id = sec.remote_id;
            let (fr, fw, limit) = split_rlpx_frame_rw(r, w, sec);
            *rg = ReadState::Framed(Box::new(fr));
            *wg = WriteState::Framed(Box::new(fw));
            *self.max_frame_size.lock() = Some(limit);
            Ok(remote_id)
        })
    }

    fn do_proto_handshake<'a>(
        &'a self,
        our: &'a ProtoHandshake,
    ) -> BoxFuture<'a, Result<ProtoHandshake, P2pError>> {
        Box::pin(async move {
            let hs_future = async {
                let write_fut = async {
                    let mut wg = self.writer.lock().await;
                    match &mut *wg {
                        WriteState::Framed(fw) => {
                            let mut buf = Vec::with_capacity(our.rlp_length());
                            our.rlp_encode(&mut buf);
                            fw.write_msg(Msg::from_bytes(HANDSHAKE_MSG, buf)).await
                        }
                        _ => Err(P2pError::other("transport not framed")),
                    }
                };

                let read_fut = read_protocol_handshake(self, our);
                let (read_res, write_res) = tokio::join!(read_fut, write_fut);
                let their = read_res?;
                if let Err(err) = write_res {
                    return Err(P2pError::other(format!("write error: {err}")));
                }
                Ok(their)
            };

            let rem = self
                .handshake_deadline
                .saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(P2pError::Io(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "protocol handshake timeout",
                )));
            }

            tokio::time::timeout(rem, hs_future).await.map_err(|_| {
                P2pError::Io(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "protocol handshake timeout",
                ))
            })?
        })
    }

    fn raise_frame_limit(&self) {
        if let Some(ref limit) = *self.max_frame_size.lock() {
            limit.store(MAX_FRAME_SIZE, Ordering::Release);
        }
    }

    fn close(&self, err: Option<P2pError>) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let reason = match err {
                Some(P2pError::Disc(reason)) => Some(reason),
                _ => None,
            };
            // A write in progress may be stuck. It is not waited for: `closed` ends it.
            if let Ok(mut wg) = self.writer.try_lock() {
                let goodbye = Self::say_goodbye(&mut wg, reason);
                let _ = tokio::time::timeout_at(self.close_deadline().into(), goodbye).await;
                *wg = WriteState::Closed;
            }
            self.closed.cancel();
            if let Ok(mut rg) = self.reader.try_lock() {
                *rg = ReadState::Closed;
            }
        })
    }
}

/// Helper to create an RLPx transport on a `tokio::net::TcpStream` (or duplex stream).
pub fn new_rlpx_tcp(
    stream: tokio::net::TcpStream,
) -> Arc<Rlpx<tokio::net::tcp::OwnedReadHalf, tokio::net::tcp::OwnedWriteHalf>> {
    let (r, w) = stream.into_split();
    Rlpx::new(r, w)
}

/// Convenience helper for testing/diagnostics: creates a local `ProtoHandshake`.
pub fn make_proto_handshake(
    prv: &SigningKey,
    version: u64,
    name: impl Into<String>,
    caps: Vec<crate::protocol::Cap>,
) -> ProtoHandshake {
    ProtoHandshake {
        version,
        name: name.into(),
        caps,
        listen_port: 0,
        id: privkey_id(prv),
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::sync::atomic::AtomicUsize;
    use std::task::{Context, Poll};

    use tokio::io::ReadBuf;
    use zenon_common::encoding::hex::decode_hex;
    use zenon_common::math::U256;

    use super::*;
    use crate::legacy::peer::BASE_PROTOCOL_VERSION;

    const SHORT_CODE: u64 = 0x10;
    const LONG_CODE: u64 = 1u64 << 56;

    /// Shared in-memory byte buffer noting post-header body read attempts (port of Go `countingConn`).
    #[derive(Clone, Default)]
    struct CountingWire {
        inner: Arc<SyncMutex<CountingWireInner>>,
    }

    #[derive(Default)]
    struct CountingWireInner {
        buf: Vec<u8>,
        pos: usize,
        read_since_frame: usize,
        /// For each of them, what had arrived of the body and how much room there was for more.
        body_reads: Vec<(usize, usize)>,
    }

    impl CountingWire {
        fn body_requested(&self) -> bool {
            !self.inner.lock().body_reads.is_empty()
        }

        fn next_frame(&self) {
            let mut g = self.inner.lock();
            g.read_since_frame = 0;
            g.body_reads.clear();
        }

        fn len(&self) -> usize {
            let g = self.inner.lock();
            g.buf.len() - g.pos
        }

        fn truncate(&self, n: usize) {
            let mut g = self.inner.lock();
            let new_len = g.pos + n;
            g.buf.truncate(new_len);
        }

        fn flip_byte(&self, idx: usize) {
            let mut g = self.inner.lock();
            let pos = g.pos;
            g.buf[pos + idx] ^= 0xff;
        }
    }

    impl AsyncWrite for CountingWire {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.inner.lock().buf.extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncRead for CountingWire {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            let mut g = self.inner.lock();
            if g.read_since_frame >= 32 {
                let arrived = g.read_since_frame - 32;
                g.body_reads.push((arrived, buf.remaining()));
            }
            let avail = g.buf.len() - g.pos;
            if avail == 0 {
                return Poll::Ready(Ok(()));
            }
            let n = avail.min(buf.remaining());
            let start = g.pos;
            buf.put_slice(&g.buf[start..start + n]);
            g.pos += n;
            g.read_since_frame += n;
            Poll::Ready(Ok(()))
        }
    }

    fn frame_secrets() -> Secrets {
        Secrets {
            remote_id: NodeId::ZERO,
            aes: keccak256(&[]),
            mac: keccak256(&[]),
            egress_mac: Sha3_256::new(),
            ingress_mac: Sha3_256::new(),
            token: [0u8; 32],
        }
    }

    fn new_frame_pair(
        raised: bool,
    ) -> (
        RlpxFrameWriter<CountingWire>,
        RlpxFrameReader<CountingWire>,
        CountingWire,
    ) {
        let wire = CountingWire::default();
        let (r, w, limit) = split_rlpx_frame_rw(wire.clone(), wire.clone(), frame_secrets());
        if raised {
            limit.store(MAX_FRAME_SIZE, Ordering::Release);
        }
        (w, r, wire)
    }

    fn payload_of(n: usize) -> Vec<u8> {
        (0..n).map(|i| ((i * 7 + (i >> 8)) & 0xff) as u8).collect()
    }

    fn handshake_of_size(n: usize) -> ProtoHandshake {
        let key = generate_key();
        let mut hs = ProtoHandshake {
            version: BASE_PROTOCOL_VERSION,
            name: String::new(),
            caps: Vec::new(),
            listen_port: 0,
            id: privkey_id(&key),
        };
        for pad in (0..=n).rev() {
            hs.name = "a".repeat(pad);
            let len = hs.rlp_length();
            if len == n {
                return hs;
            }
            if len < n {
                break;
            }
        }
        panic!("could not build handshake of {n} bytes");
    }

    #[test]
    fn ct_eq_compares_lengths_and_every_byte() {
        for (other, same) in [
            (&[1, 2, 3][..], true),
            (&[0, 2, 3], false),
            (&[1, 0, 3], false),
            (&[1, 2, 0], false),
            (&[1, 2], false),
            (&[1, 2, 3, 0], false),
        ] {
            assert_eq!(ct_eq(&[1, 2, 3], other), same, "{other:?}");
        }
    }

    #[test]
    fn frame_bound_leaves_room_for_longest_code() {
        assert_eq!(SHORT_CODE.rlp_length(), 1);
        assert_eq!(LONG_CODE.rlp_length(), 9);
        assert_eq!(u64::MAX.rlp_length(), 9);
        assert_eq!(MAX_FRAME_SIZE, MAX_MESSAGE_SIZE + 9);
    }

    #[tokio::test]
    async fn read_msg_rejects_oversized_frame_before_reading_body() {
        for fsize in [MAX_FRAME_SIZE + 1, MAX_UINT24] {
            let (mut w, mut r, wire) = new_frame_pair(true);
            w.write_raw_header(fsize).await.unwrap();
            let err = r.read_msg().await.unwrap_err();
            assert!(err.to_string().contains("frame size"), "err={err}");
            assert!(!wire.body_requested());
        }
    }

    /// Go `readFullDoubling`: a header may claim the largest frame, but costs no more memory than
    /// what follows it is worth.
    #[tokio::test]
    async fn a_frame_takes_memory_as_it_arrives() {
        const KIB: usize = 1024;
        let assert_frugal = |wire: &CountingWire| {
            for &(arrived, room) in &wire.inner.lock().body_reads {
                let most = (2 * arrived).max(64 * KIB);
                assert!(arrived + room <= most, "{room} more after {arrived}");
            }
            assert!(wire.body_requested());
        };
        let (mut w, mut r, wire) = new_frame_pair(true);
        w.write_raw_header(MAX_FRAME_SIZE).await.unwrap();
        assert!(r.read_msg().await.is_err());
        assert_frugal(&wire);

        for size in [100, 64 * KIB - 1, 64 * KIB, 300 * KIB, 512 * KIB - 1] {
            let (mut w, mut r, wire) = new_frame_pair(true);
            let sent = payload_of(size);
            let msg = Msg::from_bytes(SHORT_CODE, sent.clone());
            w.write_msg(msg).await.unwrap();
            let received = r.read_msg().await.unwrap().read_all();
            assert_eq!(received, sent);
            // It is the frame itself, not a copy.
            assert_eq!(received.capacity(), (size + 1).next_multiple_of(16));
            assert_frugal(&wire);
        }
    }

    /// The frame bound leaves room for the longest code. A shorter code gives that room back, not
    /// to the payload.
    #[tokio::test]
    async fn frame_bound_against_payload_bound() {
        for (code, size, accepted) in [
            (SHORT_CODE, MAX_MESSAGE_SIZE, true),
            (LONG_CODE, MAX_MESSAGE_SIZE, true),
            (SHORT_CODE, MAX_MESSAGE_SIZE + 1, false),
        ] {
            let (mut w, mut r, _wire) = new_frame_pair(true);
            let p = payload_of(size as usize);
            w.write_msg(Msg::from_bytes(code, p.clone())).await.unwrap();
            match r.read_msg().await {
                Ok(mut got) => {
                    assert!(accepted, "{size} bytes accepted");
                    assert_eq!((got.code, got.size), (code, size));
                    assert_eq!(got.read_all(), p);
                }
                Err(err) => {
                    assert!(!accepted, "{size} bytes: {err}");
                    assert!(matches!(err, P2pError::MsgTooLarge), "{err}");
                }
            }
        }

        // With the longest code, already the frame is too large.
        let (mut w, mut r, wire) = new_frame_pair(true);
        w.write_raw_header(9 + MAX_MESSAGE_SIZE + 1).await.unwrap();
        let err = r.read_msg().await.unwrap_err();
        assert!(err.to_string().contains("frame size"), "{err}");
        assert!(!wire.body_requested());
    }

    /// Go `legacyPeer.WriteMsg`: a payload that the other side would refuse is not sent.
    #[tokio::test]
    async fn payloads_that_are_too_large_are_not_sent() {
        let (stream, _) = tokio::io::duplex(1);
        let (r, w) = tokio::io::split(stream);
        let transport = Rlpx::new(r, w);
        let refused = |size| {
            let payload = vec![0; size as usize];
            transport.write_msg(Msg::from_bytes(SHORT_CODE, payload))
        };
        let err = refused(MAX_MESSAGE_SIZE + 1).await.unwrap_err();
        assert!(matches!(err, P2pError::MsgTooLarge), "{err}");
        // This one is refused only because there was no handshake.
        let err = refused(MAX_MESSAGE_SIZE).await.unwrap_err();
        assert!(matches!(err, P2pError::Io(_)), "{err}");
    }

    #[tokio::test]
    async fn header_mac_precedes_size_check_and_body_controls() {
        for fsize in [64, MAX_FRAME_SIZE + 1, MAX_UINT24] {
            let (mut w, mut r, wire) = new_frame_pair(true);
            w.write_raw_header(fsize).await.unwrap();
            wire.flip_byte(20);
            let err = r.read_msg().await.unwrap_err();
            assert!(err.to_string().contains("bad header MAC"), "err={err}");
            assert!(!wire.body_requested());
        }

        // Body controls: 32 hdr + 16 body + 16 MAC = 64 bytes
        let (mut w, mut r, wire) = new_frame_pair(true);
        w.write_msg(Msg::from_bytes(7, b"hello".as_slice()))
            .await
            .unwrap();
        assert_eq!(wire.len(), 64);
        wire.truncate(40);
        assert!(r.read_msg().await.is_err());

        let (mut w, mut r, wire) = new_frame_pair(true);
        w.write_msg(Msg::from_bytes(7, b"hello".as_slice()))
            .await
            .unwrap();
        wire.flip_byte(32);
        let err = r.read_msg().await.unwrap_err();
        assert!(err.to_string().contains("bad frame MAC"));

        let (mut w, mut r, wire) = new_frame_pair(true);
        w.write_msg(Msg::from_bytes(7, b"hello".as_slice()))
            .await
            .unwrap();
        wire.flip_byte(63);
        let err = r.read_msg().await.unwrap_err();
        assert!(err.to_string().contains("bad frame MAC"));
    }

    #[tokio::test]
    async fn consecutive_frames_and_write_overflow_rejected() {
        let (mut w, mut r, wire) = new_frame_pair(true);

        // Overflowing uint32 sizes rejected without corrupting cipher state.
        for size in [u32::MAX, u32::MAX - 1] {
            let msg = Msg::with_declared_size(SHORT_CODE, size, Vec::new());
            assert!(w.write_msg(msg).await.is_err());
        }
        assert!(w
            .write_msg(Msg::with_declared_size(
                SHORT_CODE,
                MAX_FRAME_SIZE + 1,
                Vec::new()
            ))
            .await
            .is_err());

        let frames = [
            (7u64, b"one".to_vec()),
            (SHORT_CODE, payload_of(16)),
            (LONG_CODE, payload_of(1000)),
            (2u64, Vec::new()),
        ];
        for (code, p) in &frames {
            w.write_msg(Msg::from_bytes(*code, p.clone()))
                .await
                .unwrap();
        }
        for (code, p) in &frames {
            let mut got = r.read_msg().await.unwrap();
            assert_eq!(got.code, *code);
            assert_eq!(got.read_all().as_slice(), p.as_slice());
        }
        w.write_raw_header(MAX_FRAME_SIZE + 1).await.unwrap();
        wire.next_frame();
        assert!(r
            .read_msg()
            .await
            .unwrap_err()
            .to_string()
            .contains("frame size"));
        assert!(!wire.body_requested());
    }

    #[tokio::test]
    async fn handshake_phase_frame_bounds() {
        struct SingleReader(Mutex<RlpxFrameReader<CountingWire>>);
        impl MsgReader for SingleReader {
            fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
                Box::pin(async move { self.0.lock().await.read_msg().await })
            }
        }

        // The frame is the only bound of a hello: 1 byte of code and 2,056 bytes of payload.
        let largest = HANDSHAKE_FRAME_SIZE as usize - 1;
        for (size, fits) in [(2048, true), (largest, true), (largest + 1, false)] {
            let (mut w, r, _wire) = new_frame_pair(false);
            // Allow writer to send, keep reader at handshakeFrameSize.
            w.max_frame_size = Arc::new(AtomicU32::new(MAX_FRAME_SIZE));
            let hs = handshake_of_size(size);
            let mut enc = Vec::new();
            hs.rlp_encode(&mut enc);
            assert_eq!(enc.len(), size);
            w.write_msg(Msg::from_bytes(HANDSHAKE_MSG, enc))
                .await
                .unwrap();
            let read = read_protocol_handshake(&SingleReader(Mutex::new(r)), &hs).await;
            match read {
                Ok(got) => assert!(fits && got == hs, "{size}"),
                Err(err) => {
                    assert!(
                        !fits && err.to_string().contains("frame size"),
                        "{size}: {err}"
                    );
                }
            }
        }

        // Write path rejects oversized during handshake phase.
        let (mut w, _, _) = new_frame_pair(false);
        let oversized = Msg::from_bytes(SHORT_CODE, vec![0u8; largest + 1]);
        let err = w.write_msg(oversized).await.unwrap_err();
        assert!(err.to_string().contains("frame size"));
    }

    #[tokio::test]
    async fn enc_and_proto_handshake_over_duplex_and_promotion() {
        let (c1, c2) = tokio::io::duplex(64 * 1024);
        let (r1, w1) = tokio::io::split(c1);
        let (r2, w2) = tokio::io::split(c2);
        let prv1 = generate_key();
        let prv2 = generate_key();

        let init = Rlpx::new(r1, w1);
        let resp = Rlpx::new(r2, w2);
        let node2 = Node::new(
            privkey_id(&prv2),
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            30304,
            30304,
        );

        let (res1, res2) = tokio::join!(
            init.do_enc_handshake(&prv1, Some(&node2)),
            resp.do_enc_handshake(&prv2, None)
        );
        assert_eq!(res1.unwrap(), privkey_id(&prv2));
        assert_eq!(res2.unwrap(), privkey_id(&prv1));

        let hs1 = make_proto_handshake(&prv1, BASE_PROTOCOL_VERSION, "init", Vec::new());
        let hs2 = make_proto_handshake(&prv2, BASE_PROTOCOL_VERSION, "resp", Vec::new());
        let (p1, p2) = tokio::join!(init.do_proto_handshake(&hs1), resp.do_proto_handshake(&hs2));
        assert_eq!(p1.unwrap().name, "resp");
        assert_eq!(p2.unwrap().name, "init");

        init.raise_frame_limit();
        resp.raise_frame_limit();

        let big = payload_of(4096);
        let (wr, rd) = tokio::join!(
            init.write_msg(Msg::from_bytes(0x10, big.clone())),
            resp.read_msg()
        );
        wr.unwrap();
        let mut got = rd.unwrap();
        assert_eq!(got.code, 0x10);
        assert_eq!(got.read_all().as_slice(), big.as_slice());

        // Prevent unused warning on AtomicUsize import if not used elsewhere in test module
        let _ = AtomicUsize::new(0);
    }

    /// Port of Go `TestImportPublicKeyRejectsInvalidPoint`, `TestEncHandshakeBothRolesAgree`,
    /// `TestInitiatorHandshakeRejectsInvalidResponderKey`, and `TestECIESRejectsInvalidAndOutOfRangePoints`.
    #[tokio::test]
    async fn ecies_and_handshake_reject_invalid_and_non_canonical_points() {
        for len in [64usize, 65] {
            assert!(import_public_key(&vec![0u8; len]).is_err());
        }
        let prv = generate_key();
        let full = prv.verifying_key().to_encoded_point(false);
        assert_eq!(
            import_public_key(full.as_bytes()).unwrap(),
            *prv.verifying_key()
        );
        assert_eq!(
            import_public_key(&full.as_bytes()[1..]).unwrap(),
            *prv.verifying_key()
        );

        let parse_u256 = |hex_str: &str| -> U256 {
            let b: [u8; 32] = decode_hex(hex_str).unwrap().try_into().unwrap();
            U256::from_be_bytes_32(b)
        };
        let p = parse_u256("FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F");
        let small_x = U256::ONE;
        let small_xy =
            parse_u256("4218f20ae6c646b363db68605822fb14264ca8d2587fdd6fbc750d587e76a7ee");
        let small_yx =
            parse_u256("1fe1e5ef3fceb5c135ab7741333ce5a6e80d68167653f6b2b24bcbcfaaaff507");
        let small_y = U256::ONE;
        let max_u256 = U256::MAX;
        let small_x_plus_p = small_x.checked_add(p).unwrap();
        let small_y_plus_p = small_y.checked_add(p).unwrap();

        // Control: valid ECIES roundtrip
        let ct = ecies_encrypt(prv.verifying_key(), b"valid-ecies-payload", &[], &[]).unwrap();
        assert_eq!(decrypt(&prv, &ct).unwrap(), b"valid-ecies-payload");

        let invalid = [
            (U256::ZERO, U256::ZERO),
            (U256::ONE, U256::from_u64(2)),
            (small_x_plus_p, small_xy),
            (small_yx, small_y_plus_p),
            (p, small_xy),
            (small_yx, p),
            (max_u256, max_u256),
        ];

        for (x, y) in &invalid {
            let mut raw = [0u8; 64];
            raw[..32].copy_from_slice(&x.to_be_bytes_32());
            raw[32..].copy_from_slice(&y.to_be_bytes_32());
            assert_eq!(
                ecies_generate_shared_raw(&prv, &raw),
                Err(ErrInvalidPublicKey)
            );

            let mut bad_ct = vec![0u8; ENC_AUTH_MSG_LEN];
            bad_ct[0] = 0x04;
            bad_ct[1..33].copy_from_slice(&x.to_be_bytes_32());
            bad_ct[33..65].copy_from_slice(&y.to_be_bytes_32());
            assert!(decrypt(&prv, &bad_ct).is_err());
            assert!(decode_auth_msg(&prv, None, &bad_ct).is_err());
        }

        for prefix in [0x00u8, 0x02, 0x03, 0x05] {
            let mut bad_ct = vec![0u8; ENC_AUTH_MSG_LEN];
            bad_ct[0] = prefix;
            assert!(decrypt(&prv, &bad_ct).is_err());
        }

        // End-to-end valid ECIES wrapping non-canonical remoteID
        for (x, y) in [(small_x_plus_p, small_xy), (small_yx, small_y_plus_p)] {
            let mut plain_auth = vec![0u8; AUTH_MSG_LEN];
            plain_auth[SIG_LEN + SHA_LEN..SIG_LEN + SHA_LEN + 32]
                .copy_from_slice(&x.to_be_bytes_32());
            plain_auth[SIG_LEN + SHA_LEN + 32..SIG_LEN + SHA_LEN + PUB_LEN]
                .copy_from_slice(&y.to_be_bytes_32());
            let enc = ecies_encrypt(prv.verifying_key(), &plain_auth, &[], &[]).unwrap();
            let err = decode_auth_msg(&prv, None, &enc).err().unwrap();
            assert!(err.to_string().contains("bad remoteID"), "err={err}");
        }

        // Initiator handshake rejects invalid responder ephemeral key
        let init_key = generate_key();
        let resp_key = generate_key();
        let (c1, c2) = tokio::io::duplex(4096);
        let (mut r1, mut w1) = tokio::io::split(c1);
        let (mut r2, mut w2) = tokio::io::split(c2);
        let init_pub = *init_key.verifying_key();
        let resp_task = tokio::spawn(async move {
            let mut buf = vec![0u8; ENC_AUTH_MSG_LEN];
            r2.read_exact(&mut buf).await.unwrap();
            let mut resp = vec![0u8; AUTH_RESP_LEN];
            fill_random_bytes(&mut resp[PUB_LEN..PUB_LEN + SHA_LEN]).expect("os rng");
            let enc = ecies_encrypt(&init_pub, &resp, &[], &[]).unwrap();
            w2.write_all(&enc).await.unwrap();
        });
        let err = initiator_enc_handshake(&mut r1, &mut w1, &init_key, privkey_id(&resp_key), None)
            .await
            .err()
            .unwrap();
        assert!(
            err.to_string().contains("not a point on the curve"),
            "err={err}"
        );
        resp_task.await.unwrap();
    }

    /// Which fields of the two handshake messages the receiving side checks. The expectations are
    /// the answers of Go `DoEncHandshakeServer` and `DoEncHandshakeClient`.
    #[test]
    fn handshake_messages_are_checked_field_by_field() {
        type Edit = fn(&mut Vec<u8>);
        let (key, dialer_key) = (generate_key(), generate_key());
        let altered = |sealed: &[u8], to: &SigningKey, edit: Edit| {
            let mut plain = decrypt(to, sealed).unwrap();
            edit(&mut plain);
            ecies_encrypt(to.verifying_key(), &plain, &[], &[]).unwrap()
        };
        let mut dialer = EncHandshake::new_initiator(privkey_id(&key)).unwrap();
        let auth = dialer.auth_msg(&dialer_key, None).unwrap();
        let answer = decode_auth_msg(&key, None, &auth).unwrap();
        let resp = answer.auth_resp(None).unwrap();

        let auth_edits: [(&str, Edit, bool); 12] = [
            ("untouched", |_| {}, true),
            ("signature, r", |m| m[5] ^= 1, false),
            ("signature, s", |m| m[40] ^= 1, false),
            ("signature, v", |m| m[64] ^= 1, false),
            ("signature, v out of range", |m| m[64] = 4, false),
            ("key hash, first byte", |m| m[65] ^= 1, false),
            ("key hash, last byte", |m| m[96] ^= 1, false),
            ("static key", |m| m[160] ^= 1, false),
            ("nonce", |m| m[161] ^= 1, false),
            ("token flag", |m| m[193] ^= 1, true),
            ("a byte less", |m| m.truncate(193), false),
            ("a byte more", |m| m.push(0), false),
        ];
        let got = auth_edits.map(|(name, edit, _)| {
            let auth = altered(&auth, &key, edit);
            (name, decode_auth_msg(&key, None, &auth).is_ok())
        });
        assert_eq!(got, auth_edits.map(|(name, _, valid)| (name, valid)));

        let resp_edits: [(&str, Edit, bool); 6] = [
            ("untouched", |_| {}, true),
            ("ephemeral key", |m| m[63] ^= 1, false),
            ("nonce", |m| m[64] ^= 1, true),
            ("token flag", |m| m[96] ^= 1, true),
            ("a byte less", |m| m.truncate(96), false),
            ("a byte more", |m| m.push(0), false),
        ];
        let got = resp_edits.map(|(name, edit, _)| {
            let resp = altered(&resp, &dialer_key, edit);
            (name, dialer.decode_auth_resp(&resp, &dialer_key).is_ok())
        });
        assert_eq!(got, resp_edits.map(|(name, _, valid)| (name, valid)));
    }

    #[tokio::test]
    async fn rlpx_frame_writer_coalesces_into_single_write() {
        use std::pin::Pin;
        use std::sync::atomic::AtomicUsize;
        use std::task::{Context, Poll};

        struct CountingWriter {
            buf: Vec<u8>,
            writes: Arc<AtomicUsize>,
        }

        impl AsyncWrite for CountingWriter {
            fn poll_write(
                mut self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                buf: &[u8],
            ) -> Poll<io::Result<usize>> {
                self.writes.fetch_add(1, Ordering::SeqCst);
                self.buf.extend_from_slice(buf);
                Poll::Ready(Ok(buf.len()))
            }

            fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }

            fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }

        let init_key = generate_key();
        let resp_key = generate_key();
        let (c1, c2) = tokio::io::duplex(4096);
        let (mut r1, mut w1) = tokio::io::split(c1);
        let (mut r2, mut w2) = tokio::io::split(c2);
        let resp_id = privkey_id(&resp_key);
        let (s1, s2) = tokio::join!(
            initiator_enc_handshake(&mut r1, &mut w1, &init_key, resp_id, None),
            receiver_enc_handshake(&mut r2, &mut w2, &resp_key, None),
        );
        let (sec1, sec2) = (s1.unwrap(), s2.unwrap());

        let writes = Arc::new(AtomicUsize::new(0));
        let cw = CountingWriter {
            buf: Vec::new(),
            writes: Arc::clone(&writes),
        };
        let (_, mut fw, _) = split_rlpx_frame_rw(tokio::io::empty(), cw, sec1);
        fw.write_msg(Msg::from_bytes(0x10, b"hello-coalesce".to_vec()))
            .await
            .unwrap();
        assert_eq!(
            writes.load(Ordering::SeqCst),
            1,
            "RLPx frame header+body+MAC must be emitted in a single write call"
        );

        let wire = fw.writer.buf;
        let (mut fr, _, _) = split_rlpx_frame_rw(wire.as_slice(), tokio::io::sink(), sec2);
        let mut msg = fr.read_msg().await.unwrap();
        assert_eq!(msg.code, 0x10);
        assert_eq!(msg.read_all().as_slice(), b"hello-coalesce");
    }

    #[tokio::test]
    async fn rlpx_shared_handshake_deadline_bounds_enc_and_proto() {
        let init_key = generate_key();
        let resp_key = generate_key();
        let resp_node = Node::new(
            privkey_id(&resp_key),
            "127.0.0.1".parse().unwrap(),
            30303,
            30303,
        );
        let (c1, c2) = tokio::io::duplex(4096);
        let (r1, w1) = tokio::io::split(c1);
        let (r2, w2) = tokio::io::split(c2);

        // The responder takes half of the initiator's budget for BOTH handshakes for the first one.
        const BUDGET: Duration = Duration::from_secs(1);
        const DELAY: Duration = Duration::from_millis(500);
        let start = Instant::now();
        let init_rlpx = Rlpx::with_handshake_deadline(r1, w1, start + BUDGET);
        let resp_rlpx = Rlpx::new(r2, w2);

        let resp_key_c = resp_key.clone();
        let resp_task = tokio::spawn(async move {
            // Delay the encryption handshake, then stall before the proto handshake.
            tokio::time::sleep(DELAY).await;
            let _ = resp_rlpx.do_enc_handshake(&resp_key_c, None).await;
            tokio::time::sleep(BUDGET * 5).await;
        });

        init_rlpx
            .do_enc_handshake(&init_key, Some(&resp_node))
            .await
            .expect("enc handshake should succeed within the budget");

        let our = make_proto_handshake(&init_key, 4, "init", vec![]);
        let err = init_rlpx
            .do_proto_handshake(&our)
            .await
            .expect_err("proto handshake must time out under remaining shared deadline");
        let elapsed = start.elapsed();
        assert!(
            matches!(err, P2pError::Io(ref e) if e.kind() == io::ErrorKind::TimedOut),
            "expected TimedOut, got {err:?}"
        );
        // A budget that began again after the encryption handshake would last until then.
        assert!(
            elapsed < DELAY + BUDGET,
            "proto handshake appears to have reset the deadline: elapsed={elapsed:?}"
        );
        resp_task.abort();
    }

    /// Go `frameDeadline`: until the peer is admitted, also the reason for turning it away has to be
    /// out by the deadline of the handshakes.
    #[tokio::test]
    async fn closing_does_not_pass_the_handshake_deadline() {
        for admitted in [false, true] {
            // The other side does not read, and there is no room for a frame.
            let (stream, _other) = tokio::io::duplex(16);
            let (r, w) = tokio::io::split(stream);
            let (_, writer, limit) = split_rlpx_frame_rw(tokio::io::empty(), w, frame_secrets());
            let transport = Rlpx {
                reader: Mutex::new(ReadState::Raw(r)),
                writer: Mutex::new(WriteState::Framed(Box::new(writer))),
                max_frame_size: SyncMutex::new(Some(limit)),
                handshake_deadline: Instant::now(),
                closed: CancellationToken::new(),
            };
            if admitted {
                transport.raise_frame_limit();
            }
            let start = Instant::now();
            let reason = P2pError::Disc(DiscReason::TOO_MANY_PEERS);
            transport.close(Some(reason)).await;
            let waited = start.elapsed() >= DISC_WRITE_TIMEOUT;
            assert_eq!(waited, admitted, "{:?}", start.elapsed());
        }
    }

    #[tokio::test]
    async fn read_protocol_handshake_disc_reason() {
        let key = generate_key();
        let our = make_proto_handshake(&key, 4, "local", vec![]);
        for (raw, want) in [
            (&[0xc2u8, 0x03, 0x04][..], DiscReason::USELESS_PEER),
            (&[0xc1u8, 0x03, 0x00][..], DiscReason::PROTOCOL_ERROR),
            (&[0xc0u8][..], DiscReason::REQUESTED),
        ] {
            let (a, b) = crate::message::msg_pipe();
            let raw_bytes = raw.to_vec();
            let writer = tokio::spawn(async move {
                a.write_msg(Msg::from_bytes(DISC_MSG, raw_bytes))
                    .await
                    .unwrap();
            });
            let err = read_protocol_handshake(&*b, &our).await.unwrap_err();
            writer.await.unwrap();
            assert!(
                matches!(err, P2pError::RemoteDisc(r) if r == want),
                "raw={raw:02x?}: want RemoteDisc({want}), got {err:?}"
            );
        }
    }
}
