//! RFC 8439 ChaCha20-Poly1305 AEAD (`#![forbid(unsafe_code)]`, zero extra crates).
//!
//! Used by P2P-A `Noise_XX_25519_ChaChaPoly_SHA256` (`noise.rs`).
//! - 20-round ChaCha20 block function (`counter = 0` derives one-time Poly1305 `(r, s)` key;
//!   `counter >= 1` generates keystream).
//! - 5×26-bit limb `GF(2^130 - 5)` Poly1305 MAC over `pad16(aad) || pad16(ct) || le_u64(|aad|) || le_u64(|ct|)`.
//! - Constant-time 16-byte tag verification (zero secret-dependent branches).
//! - Explicit `Zeroize` of key schedules and one-time keys on drop.

#![forbid(unsafe_code)]

use k256::elliptic_curve::zeroize::Zeroize;

/// ChaCha20-Poly1305 authentication tag length in bytes (128 bits).
pub const TAG_LEN: usize = 16;

/// ChaCha20-Poly1305 key length in bytes (256 bits).
pub const KEY_LEN: usize = 32;

/// ChaCha20-Poly1305 nonce length in bytes (96 bits).
pub const NONCE_LEN: usize = 12;

/// RFC 8439 maximum plaintext length (`(2^32 - 1) * 64` bytes).
const MAX_PLAINTEXT_LEN: u64 = ((u32::MAX as u64) - 1) * 64;

/// Error returned by ChaCha20-Poly1305 AEAD operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AeadError {
    /// Ciphertext is shorter than the 16-byte authentication tag.
    CiphertextTooShort,
    /// Authentication tag verification failed (ciphertext/AAD/nonce/key mismatch).
    AuthenticationFailed,
    /// Plaintext exceeds RFC 8439 32-bit block-counter capacity.
    PayloadTooLarge,
}

impl std::fmt::Display for AeadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CiphertextTooShort => f.write_str("aead: ciphertext shorter than 16-byte tag"),
            Self::AuthenticationFailed => f.write_str("aead: authentication tag mismatch"),
            Self::PayloadTooLarge => f.write_str("aead: payload exceeds ChaCha20 counter limit"),
        }
    }
}

impl std::error::Error for AeadError {}

#[inline]
fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(16);

    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(12);

    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(8);

    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(7);
}

#[inline]
fn read_le_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Computes one 64-byte RFC 8439 §2.3 ChaCha20 block for `(key, counter, nonce)`.
pub fn chacha20_block(key: &[u8; KEY_LEN], counter: u32, nonce: &[u8; NONCE_LEN]) -> [u8; 64] {
    let mut initial = [
        0x6170_7865,
        0x3320_646e,
        0x7962_2d32,
        0x6b20_6574,
        read_le_u32(&key[0..4]),
        read_le_u32(&key[4..8]),
        read_le_u32(&key[8..12]),
        read_le_u32(&key[12..16]),
        read_le_u32(&key[16..20]),
        read_le_u32(&key[20..24]),
        read_le_u32(&key[24..28]),
        read_le_u32(&key[28..32]),
        counter,
        read_le_u32(&nonce[0..4]),
        read_le_u32(&nonce[4..8]),
        read_le_u32(&nonce[8..12]),
    ];

    let mut working = initial;
    for _ in 0..10 {
        // Column rounds.
        quarter_round(&mut working, 0, 4, 8, 12);
        quarter_round(&mut working, 1, 5, 9, 13);
        quarter_round(&mut working, 2, 6, 10, 14);
        quarter_round(&mut working, 3, 7, 11, 15);
        // Diagonal rounds.
        quarter_round(&mut working, 0, 5, 10, 15);
        quarter_round(&mut working, 1, 6, 11, 12);
        quarter_round(&mut working, 2, 7, 8, 13);
        quarter_round(&mut working, 3, 4, 9, 14);
    }

    let mut out = [0u8; 64];
    for i in 0..16 {
        let word = working[i].wrapping_add(initial[i]).to_le_bytes();
        out[i * 4..i * 4 + 4].copy_from_slice(&word);
    }

    initial.zeroize();
    working.zeroize();
    out
}

/// Applies the RFC 8439 §2.4 ChaCha20 XOR stream in place starting at `initial_counter`.
pub fn chacha20_xor_in_place(
    key: &[u8; KEY_LEN],
    initial_counter: u32,
    nonce: &[u8; NONCE_LEN],
    buf: &mut [u8],
) {
    let mut counter = initial_counter;
    for chunk in buf.chunks_mut(64) {
        let mut block = chacha20_block(key, counter, nonce);
        for (dst, &k) in chunk.iter_mut().zip(block.iter()) {
            *dst ^= k;
        }
        block.zeroize();
        counter = counter.wrapping_add(1);
    }
}

/// 5×26-bit limb Poly1305 state (`GF(2^130 - 5)`, Donna formulation).
struct Poly1305 {
    r: [u32; 5],
    s: [u32; 4],
    h: [u32; 5],
    buf: [u8; 16],
    buf_len: usize,
}

impl Drop for Poly1305 {
    fn drop(&mut self) {
        self.r.zeroize();
        self.s.zeroize();
        self.h.zeroize();
        self.buf.zeroize();
        self.buf_len = 0;
    }
}

impl Poly1305 {
    fn new(key: &[u8; 32]) -> Self {
        let t0 = read_le_u32(&key[0..4]);
        let t1 = read_le_u32(&key[4..8]);
        let t2 = read_le_u32(&key[8..12]);
        let t3 = read_le_u32(&key[12..16]);

        // Clamp r per RFC 8439 §2.5 into five 26-bit limbs.
        let r0 = t0 & 0x03ff_ffff;
        let r1 = ((t0 >> 26) | (t1 << 6)) & 0x03ff_ff03;
        let r2 = ((t1 >> 20) | (t2 << 12)) & 0x03ff_c0ff;
        let r3 = ((t2 >> 14) | (t3 << 18)) & 0x03f0_3fff;
        let r4 = (t3 >> 8) & 0x000f_ffff;

        let s = [
            read_le_u32(&key[16..20]),
            read_le_u32(&key[20..24]),
            read_le_u32(&key[24..28]),
            read_le_u32(&key[28..32]),
        ];

        Self {
            r: [r0, r1, r2, r3, r4],
            s,
            h: [0; 5],
            buf: [0; 16],
            buf_len: 0,
        }
    }

    fn process_block(&mut self, block: &[u8; 16], is_final_partial: bool) {
        let hibit: u32 = if is_final_partial { 0 } else { 1 << 24 };

        let t0 = read_le_u32(&block[0..4]);
        let t1 = read_le_u32(&block[4..8]);
        let t2 = read_le_u32(&block[8..12]);
        let t3 = read_le_u32(&block[12..16]);

        let h0 = u64::from(self.h[0] + (t0 & 0x03ff_ffff));
        let h1 = u64::from(self.h[1] + (((t0 >> 26) | (t1 << 6)) & 0x03ff_ffff));
        let h2 = u64::from(self.h[2] + (((t1 >> 20) | (t2 << 12)) & 0x03ff_ffff));
        let h3 = u64::from(self.h[3] + (((t2 >> 14) | (t3 << 18)) & 0x03ff_ffff));
        let h4 = u64::from(self.h[4] + ((t3 >> 8) | hibit));

        let r0 = u64::from(self.r[0]);
        let r1 = u64::from(self.r[1]);
        let r2 = u64::from(self.r[2]);
        let r3 = u64::from(self.r[3]);
        let r4 = u64::from(self.r[4]);

        let s1 = r1 * 5;
        let s2 = r2 * 5;
        let s3 = r3 * 5;
        let s4 = r4 * 5;

        let d0 = h0 * r0 + h1 * s4 + h2 * s3 + h3 * s2 + h4 * s1;
        let mut d1 = h0 * r1 + h1 * r0 + h2 * s4 + h3 * s3 + h4 * s2;
        let mut d2 = h0 * r2 + h1 * r1 + h2 * r0 + h3 * s4 + h4 * s3;
        let mut d3 = h0 * r3 + h1 * r2 + h2 * r1 + h3 * r0 + h4 * s4;
        let mut d4 = h0 * r4 + h1 * r3 + h2 * r2 + h3 * r1 + h4 * r0;

        // Partial reduction mod 2^130 - 5.
        let mut c = d0 >> 26;
        let mut h0_out = (d0 as u32) & 0x03ff_ffff;
        d1 += c;
        c = d1 >> 26;
        let mut h1_out = (d1 as u32) & 0x03ff_ffff;
        d2 += c;
        c = d2 >> 26;
        let h2_out = (d2 as u32) & 0x03ff_ffff;
        d3 += c;
        c = d3 >> 26;
        let h3_out = (d3 as u32) & 0x03ff_ffff;
        d4 += c;
        c = d4 >> 26;
        let h4_out = (d4 as u32) & 0x03ff_ffff;

        h0_out += (c as u32) * 5;
        let c2 = h0_out >> 26;
        h0_out &= 0x03ff_ffff;
        h1_out += c2;

        self.h = [h0_out, h1_out, h2_out, h3_out, h4_out];
    }

    fn update(&mut self, mut data: &[u8]) {
        if self.buf_len > 0 {
            let need = 16 - self.buf_len;
            let take = need.min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 16 {
                let blk = self.buf;
                self.buf_len = 0;
                self.process_block(&blk, false);
            }
        }

        while data.len() >= 16 {
            let mut blk = [0u8; 16];
            blk.copy_from_slice(&data[..16]);
            self.process_block(&blk, false);
            data = &data[16..];
        }

        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn pad16(&mut self) {
        if self.buf_len > 0 {
            let rem = 16 - self.buf_len;
            let zeros = [0u8; 16];
            self.update(&zeros[..rem]);
        }
    }

    fn finalize(mut self) -> [u8; TAG_LEN] {
        if self.buf_len > 0 {
            let mut blk = [0u8; 16];
            blk[..self.buf_len].copy_from_slice(&self.buf[..self.buf_len]);
            blk[self.buf_len] = 1;
            self.buf_len = 0;
            self.process_block(&blk, true);
        }

        // Full carry propagation.
        let mut h0 = self.h[0];
        let mut h1 = self.h[1];
        let mut h2 = self.h[2];
        let mut h3 = self.h[3];
        let mut h4 = self.h[4];

        let mut c = h1 >> 26;
        h1 &= 0x03ff_ffff;
        h2 += c;
        c = h2 >> 26;
        h2 &= 0x03ff_ffff;
        h3 += c;
        c = h3 >> 26;
        h3 &= 0x03ff_ffff;
        h4 += c;
        c = h4 >> 26;
        h4 &= 0x03ff_ffff;
        h0 += c * 5;
        c = h0 >> 26;
        h0 &= 0x03ff_ffff;
        h1 += c;

        // Compute g = h + 5 - 2^130 to test whether h >= 2^130 - 5 in constant time.
        let mut g0 = h0.wrapping_add(5);
        c = g0 >> 26;
        g0 &= 0x03ff_ffff;
        let mut g1 = h1.wrapping_add(c);
        c = g1 >> 26;
        g1 &= 0x03ff_ffff;
        let mut g2 = h2.wrapping_add(c);
        c = g2 >> 26;
        g2 &= 0x03ff_ffff;
        let mut g3 = h3.wrapping_add(c);
        c = g3 >> 26;
        g3 &= 0x03ff_ffff;
        let g4 = h4.wrapping_add(c).wrapping_sub(1 << 26);

        // Select g if h >= p (g4 bit 31 == 0), else h (g4 bit 31 == 1).
        let mask = (g4 >> 31).wrapping_sub(1);
        g0 &= mask;
        g1 &= mask;
        g2 &= mask;
        g3 &= mask;
        let inv_mask = !mask;
        h0 = (h0 & inv_mask) | g0;
        h1 = (h1 & inv_mask) | g1;
        h2 = (h2 & inv_mask) | g2;
        h3 = (h3 & inv_mask) | g3;
        let h4_final = (h4 & inv_mask) | (g4 & mask);

        // Recombine 26-bit limbs into four 32-bit words mod 2^128.
        let f0 = h0 | (h1 << 26);
        let f1 = (h1 >> 6) | (h2 << 20);
        let f2 = (h2 >> 12) | (h3 << 14);
        let f3 = (h3 >> 18) | (h4_final << 8);

        // Add s mod 2^128.
        let mut f = u64::from(f0) + u64::from(self.s[0]);
        let w0 = f as u32;
        f = u64::from(f1) + u64::from(self.s[1]) + (f >> 32);
        let w1 = f as u32;
        f = u64::from(f2) + u64::from(self.s[2]) + (f >> 32);
        let w2 = f as u32;
        f = u64::from(f3) + u64::from(self.s[3]) + (f >> 32);
        let w3 = f as u32;

        let mut tag = [0u8; TAG_LEN];
        tag[0..4].copy_from_slice(&w0.to_le_bytes());
        tag[4..8].copy_from_slice(&w1.to_le_bytes());
        tag[8..12].copy_from_slice(&w2.to_le_bytes());
        tag[12..16].copy_from_slice(&w3.to_le_bytes());
        tag
    }
}

/// Computes the RFC 8439 §2.5 Poly1305 16-byte MAC over `msg` using one-time `key`.
pub fn poly1305_mac(key: &[u8; 32], msg: &[u8]) -> [u8; TAG_LEN] {
    let mut poly = Poly1305::new(key);
    poly.update(msg);
    poly.finalize()
}

fn compute_aead_tag(
    key: &[u8; KEY_LEN],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    ciphertext: &[u8],
) -> [u8; TAG_LEN] {
    let mut block0 = chacha20_block(key, 0, nonce);
    let mut ot_key = [0u8; 32];
    ot_key.copy_from_slice(&block0[..32]);
    block0.zeroize();

    let mut poly = Poly1305::new(&ot_key);
    ot_key.zeroize();

    poly.update(aad);
    poly.pad16();
    poly.update(ciphertext);
    poly.pad16();

    let mut lens = [0u8; 16];
    lens[0..8].copy_from_slice(&(aad.len() as u64).to_le_bytes());
    lens[8..16].copy_from_slice(&(ciphertext.len() as u64).to_le_bytes());
    poly.update(&lens);
    poly.finalize()
}

/// Constant-time 16-byte slice comparison (zero secret-dependent branches).
#[inline]
pub fn ct_eq_16(a: &[u8; TAG_LEN], b: &[u8; TAG_LEN]) -> bool {
    let mut diff = 0u8;
    for i in 0..TAG_LEN {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Encrypts `plaintext` with `aad`, returning `ciphertext || tag[16]`.
pub fn encrypt(
    key: &[u8; KEY_LEN],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, AeadError> {
    if (plaintext.len() as u64) > MAX_PLAINTEXT_LEN {
        return Err(AeadError::PayloadTooLarge);
    }
    let mut out = Vec::with_capacity(plaintext.len() + TAG_LEN);
    out.extend_from_slice(plaintext);
    chacha20_xor_in_place(key, 1, nonce, &mut out);
    let tag = compute_aead_tag(key, nonce, aad, &out);
    out.extend_from_slice(&tag);
    Ok(out)
}

/// Decrypts `ciphertext_with_tag` (`ct || tag[16]`), authenticating `aad` before returning plaintext.
pub fn decrypt(
    key: &[u8; KEY_LEN],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    ciphertext_with_tag: &[u8],
) -> Result<Vec<u8>, AeadError> {
    if ciphertext_with_tag.len() < TAG_LEN {
        return Err(AeadError::CiphertextTooShort);
    }
    let ct_len = ciphertext_with_tag.len() - TAG_LEN;
    if (ct_len as u64) > MAX_PLAINTEXT_LEN {
        return Err(AeadError::PayloadTooLarge);
    }
    let (ct, tag_slice) = ciphertext_with_tag.split_at(ct_len);
    let mut expected_tag = [0u8; TAG_LEN];
    expected_tag.copy_from_slice(tag_slice);

    let computed_tag = compute_aead_tag(key, nonce, aad, ct);
    if !ct_eq_16(&computed_tag, &expected_tag) {
        return Err(AeadError::AuthenticationFailed);
    }

    let mut plain = ct.to_vec();
    chacha20_xor_in_place(key, 1, nonce, &mut plain);
    Ok(plain)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_common::encoding::hex::decode_hex;

    fn hex(s: &str) -> Vec<u8> {
        let cleaned: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        decode_hex(&cleaned).expect("valid test hex")
    }

    fn hex32(s: &str) -> [u8; 32] {
        hex(s).try_into().expect("32 bytes")
    }

    fn hex12(s: &str) -> [u8; 12] {
        hex(s).try_into().expect("12 bytes")
    }

    fn hex16(s: &str) -> [u8; 16] {
        hex(s).try_into().expect("16 bytes")
    }

    /// RFC 8439 §2.3.2 ChaCha20 block function test vector.
    #[test]
    fn rfc8439_section_2_3_2_block_vector() {
        let key = hex32("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f");
        let nonce = hex12("000000090000004a00000000");
        let block = chacha20_block(&key, 1, &nonce);
        let expected = hex("10f1e7e4d13b5915500fdd1fa32071c4 \
             c7d1f4c733c068030422aa9ac3d46c4e \
             d2826446079faa0914c2d705d98b02a2 \
             b5129cd1de164eb9cbd083e8a2503c4e");
        assert_eq!(block.as_slice(), expected.as_slice());
    }

    /// RFC 8439 §2.4.2 ChaCha20 stream encryption test vector ("Sunscreen").
    #[test]
    fn rfc8439_section_2_4_2_chacha20_encryption() {
        let key = hex32("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f");
        let nonce = hex12("000000000000004a00000000");
        let mut buf = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.".to_vec();
        chacha20_xor_in_place(&key, 1, &nonce, &mut buf);
        let expected = hex("6e2e359a2568f98041ba0728dd0d6981 \
             e97e7aec1d4360c20a27afccfd9fae0b \
             f91b65c5524733ab8f593dabcd62b357 \
             1639d624e65152ab8f530c359f0861d8 \
             07ca0dbf500d6a6156a38e088a22b65e \
             52bc514d16ccf806818ce91ab7793736 \
             5af90bbf74a35be6b40b8eedf2785e42 \
             874d");
        assert_eq!(buf, expected);
    }

    /// RFC 8439 §2.5.2 Poly1305 MAC test vector.
    #[test]
    fn rfc8439_section_2_5_2_poly1305() {
        let key = hex32("85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b");
        let msg = b"Cryptographic Forum Research Group";
        let tag = poly1305_mac(&key, msg);
        assert_eq!(tag, hex16("a8061dc1305136c6c22b8baf0c0127a9"));
    }

    /// RFC 8439 §2.8.2 AEAD ChaCha20-Poly1305 full test vector.
    #[test]
    fn rfc8439_section_2_8_2_aead() {
        let key = hex32("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f");
        let nonce = hex12("070000004041424344454647");
        let aad = hex("50515253c0c1c2c3c4c5c6c7");
        let pt = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
        let expected_ct = hex("d31a8d34648e60db7b86afbc53ef7ec2 \
             a4aded51296e08fea9e2b5a736ee62d6 \
             3dbea45e8ca9671282fafb69da92728b \
             1a71de0a9e060b2905d6a5b67ecd3b36 \
             92ddbd7f2d778b8c9803aee328091b58 \
             fab324e4fad675945585808b4831d7bc \
             3ff4def08e4b7a9de576d26586cec64b \
             6116");
        let expected_tag = hex16("1ae10b594f09e26a7e902ecbd0600691");

        let sealed = encrypt(&key, &nonce, &aad, pt).expect("encrypt");
        assert_eq!(&sealed[..pt.len()], expected_ct.as_slice());
        assert_eq!(&sealed[pt.len()..], expected_tag.as_slice());

        let opened = decrypt(&key, &nonce, &aad, &sealed).expect("decrypt");
        assert_eq!(opened.as_slice(), pt.as_slice());
    }

    /// RFC 8439 Appendix A.5 AEAD test vector.
    #[test]
    fn rfc8439_appendix_a5_aead() {
        let key = hex32("1c9240a5eb55d38af333888604f6b5f0473917c1402b80099dca5cbc207075c0");
        let nonce = hex12("000000000102030405060708");
        let aad = hex("f33388860000000000004e91");
        let pt = hex("496e7465726e65742d44726166747320 \
             61726520647261667420646f63756d65 \
             6e74732076616c696420666f72206120 \
             6d6178696d756d206f6620736978206d \
             6f6e74687320616e64206d6179206265 \
             20757064617465642c207265706c6163 \
             65642c206f72206f62736f6c65746564 \
             206279206f7468657220646f63756d65 \
             6e747320617420616e792074696d652e \
             20497420697320696e617070726f7072 \
             6961746520746f2075736520496e7465 \
             726e65742d4472616674732061732072 \
             65666572656e6365206d617465726961 \
             6c206f7220746f206369746520746865 \
             6d206f74686572207468616e20617320 \
             2fe2809c776f726b20696e2070726f67 \
             726573732e2fe2809d");
        let expected_ct = hex("64a0861575861af460f062c79be643bd \
             5e805cfd345cf389f108670ac76c8cb2 \
             4c6cfc18755d43eea09ee94e382d26b0 \
             bdb7b73c321b0100d4f03b7f355894cf \
             332f830e710b97ce98c8a84abd0b9481 \
             14ad176e008d33bd60f982b1ff37c855 \
             9797a06ef4f0ef61c186324e2b350638 \
             3606907b6a7c02b0f9f6157b53c867e4 \
             b9166c767b804d46a59b5216cde7a4e9 \
             9040c5a40433225ee282a1b0a06c523e \
             af4534d7f83fa1155b0047718cbc546a \
             0d072b04b3564eea1b422273f548271a \
             0bb2316053fa76991955ebd63159434e \
             cebb4e466dae5a1073a6727627097a10 \
             49e617d91d361094fa68f0ff77987130 \
             305beaba2eda04df997b714d6c6f2c29 \
             a6ad5cb4022b02709b");
        let expected_tag = hex16("eead9d67890cbb22392336fea1851f38");

        let sealed = encrypt(&key, &nonce, &aad, &pt).expect("encrypt");
        assert_eq!(&sealed[..pt.len()], expected_ct.as_slice());
        assert_eq!(&sealed[pt.len()..], expected_tag.as_slice());
        assert_eq!(decrypt(&key, &nonce, &aad, &sealed).expect("decrypt"), pt);
    }

    /// Authentic Google/C2SP Project Wycheproof `chacha20_poly1305_test.json` suite
    /// (`testdata/vectors/wycheproof_chacha20_poly1305.json`, all 325 test cases across 10 groups).
    #[test]
    fn wycheproof_chacha20_poly1305_vectors_and_tamper_checks() {
        #[derive(serde::Deserialize)]
        struct WycheproofFile {
            #[serde(rename = "numberOfTests")]
            number_of_tests: usize,
            #[serde(rename = "testGroups")]
            test_groups: Vec<WycheproofGroup>,
        }
        #[derive(serde::Deserialize)]
        struct WycheproofGroup {
            #[serde(rename = "keySize")]
            key_size: usize,
            #[serde(rename = "ivSize")]
            iv_size: usize,
            #[serde(rename = "tagSize")]
            tag_size: usize,
            tests: Vec<WycheproofCase>,
        }
        #[derive(serde::Deserialize)]
        struct WycheproofCase {
            #[serde(rename = "tcId")]
            tc_id: usize,
            key: String,
            iv: String,
            aad: String,
            msg: String,
            ct: String,
            tag: String,
            result: String,
        }

        let raw = include_str!("../../../../testdata/vectors/wycheproof_chacha20_poly1305.json");
        let suite: WycheproofFile = serde_json::from_str(raw).expect("parse wycheproof json");
        let mut executed = 0usize;
        let mut valid_count = 0usize;
        let mut invalid_count = 0usize;

        for group in &suite.test_groups {
            for tc in &group.tests {
                executed += 1;
                let key_bytes = hex(&tc.key);
                let iv_bytes = hex(&tc.iv);
                let aad = hex(&tc.aad);
                let msg = hex(&tc.msg);
                let ct = hex(&tc.ct);
                let tag = hex(&tc.tag);

                // Non-standard key/IV/tag sizes must never validate under RFC 8439 ChaCha20-Poly1305.
                if group.key_size != 256
                    || group.iv_size != 96
                    || group.tag_size != 128
                    || key_bytes.len() != KEY_LEN
                    || iv_bytes.len() != NONCE_LEN
                    || tag.len() != TAG_LEN
                {
                    assert_eq!(
                        tc.result, "invalid",
                        "Wycheproof tcId={} unexpected valid non-RFC8439 dimensions",
                        tc.tc_id
                    );
                    invalid_count += 1;
                    continue;
                }

                let mut key = [0u8; KEY_LEN];
                key.copy_from_slice(&key_bytes);
                let mut nonce = [0u8; NONCE_LEN];
                nonce.copy_from_slice(&iv_bytes);
                let mut sealed = Vec::with_capacity(ct.len() + tag.len());
                sealed.extend_from_slice(&ct);
                sealed.extend_from_slice(&tag);

                match tc.result.as_str() {
                    "valid" => {
                        valid_count += 1;
                        let enc = encrypt(&key, &nonce, &aad, &msg)
                            .unwrap_or_else(|e| panic!("tcId={} encrypt failed: {e}", tc.tc_id));
                        assert_eq!(enc, sealed, "tcId={} ciphertext/tag mismatch", tc.tc_id);
                        let dec = decrypt(&key, &nonce, &aad, &sealed)
                            .unwrap_or_else(|e| panic!("tcId={} decrypt failed: {e}", tc.tc_id));
                        assert_eq!(dec, msg, "tcId={} plaintext mismatch", tc.tc_id);
                    }
                    "invalid" => {
                        invalid_count += 1;
                        assert!(
                            decrypt(&key, &nonce, &aad, &sealed).is_err(),
                            "tcId={} invalid Wycheproof vector must be rejected",
                            tc.tc_id
                        );
                    }
                    other => panic!("tcId={} unexpected Wycheproof result: {other}", tc.tc_id),
                }
            }
        }

        assert_eq!(executed, suite.number_of_tests);
        assert!(
            executed >= 300,
            "expected full Wycheproof suite, got {executed}"
        );
        assert!(
            valid_count >= 230,
            "expected >=230 valid cases, got {valid_count}"
        );
        assert!(
            invalid_count >= 60,
            "expected >=60 invalid cases, got {invalid_count}"
        );

        // Truncated ciphertexts (< 16 bytes) MUST fail with CiphertextTooShort.
        let k0 = [0u8; KEY_LEN];
        let n0 = [0u8; NONCE_LEN];
        let sealed0 = encrypt(&k0, &n0, &[], &[]).unwrap();
        for len in 0..TAG_LEN {
            assert_eq!(
                decrypt(&k0, &n0, &[], &sealed0[..len]),
                Err(AeadError::CiphertextTooShort)
            );
        }
    }
}
