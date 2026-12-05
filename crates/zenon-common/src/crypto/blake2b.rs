//! Pure-Rust `#![forbid(unsafe_code)]` RFC 7693 BLAKE2b (12-round, 1..=64 byte output).
//!
//! Replaces the `blake2` crate for `blake2b_256`, `blake2b_512`, and Argon2id `H'`
//! variable-length hashing.

#![forbid(unsafe_code)]

const IV: [u64; 8] = [
    0x6a09_e667_f3bc_c908,
    0xbb67_ae85_84ca_a73b,
    0x3c6e_f372_fe94_f82b,
    0xa54f_f53a_5f1d_36f1,
    0x510e_527f_ade6_82d1,
    0x9b05_688c_2b3e_6c1f,
    0x1f83_d9ab_fb41_bd6b,
    0x5be0_cd19_137e_2179,
];

const SIGMA: [[usize; 16]; 10] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];

/// Incremental RFC 7693 BLAKE2b hasher supporting arbitrary output length `1..=64`.
#[derive(Clone)]
pub struct Blake2b {
    h: [u64; 8],
    t: u128,
    buf: [u8; 128],
    buf_len: usize,
    out_len: usize,
}

impl Blake2b {
    /// Creates an unkeyed BLAKE2b hasher producing `out_len` bytes (`1..=64`).
    ///
    /// # Panics
    /// Panics if `out_len == 0 || out_len > 64`.
    #[must_use]
    pub fn new(out_len: usize) -> Self {
        Self::new_keyed(out_len, &[])
    }

    /// Creates a BLAKE2b hasher with an optional key (`0..=64` bytes) and `out_len` (`1..=64`).
    ///
    /// # Panics
    /// Panics if `out_len == 0 || out_len > 64 || key.len() > 64`.
    #[must_use]
    pub fn new_keyed(out_len: usize, key: &[u8]) -> Self {
        assert!(
            (1..=64).contains(&out_len),
            "BLAKE2b out_len must be 1..=64"
        );
        assert!(key.len() <= 64, "BLAKE2b key length must be <= 64");

        let mut h = IV;
        h[0] ^= 0x0101_0000 ^ ((key.len() as u64) << 8) ^ (out_len as u64);

        let mut state = Self {
            h,
            t: 0,
            buf: [0u8; 128],
            buf_len: 0,
            out_len,
        };
        if !key.is_empty() {
            let mut key_block = [0u8; 128];
            key_block[..key.len()].copy_from_slice(key);
            state.update(&key_block);
        }
        state
    }

    /// Feeds `input` bytes into the hasher.
    pub fn update(&mut self, mut input: &[u8]) {
        if input.is_empty() {
            return;
        }
        while !input.is_empty() {
            if self.buf_len == 128 {
                self.t = self.t.wrapping_add(128);
                let block = self.buf;
                compress(&mut self.h, &block, self.t, false);
                self.buf_len = 0;
            }
            let take = (128 - self.buf_len).min(input.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
            self.buf_len += take;
            input = &input[take..];
        }
    }

    /// Finalizes the hash into `out` (which MUST have length `== self.out_len`).
    ///
    /// # Panics
    /// Panics if `out.len() != self.out_len`.
    pub fn finalize_into(mut self, out: &mut [u8]) {
        assert_eq!(
            out.len(),
            self.out_len,
            "BLAKE2b output buffer size mismatch"
        );
        self.t = self.t.wrapping_add(self.buf_len as u128);
        self.buf[self.buf_len..128].fill(0);
        let block = self.buf;
        compress(&mut self.h, &block, self.t, true);

        let mut full = [0u8; 64];
        for (i, &word) in self.h.iter().enumerate() {
            full[i * 8..(i + 1) * 8].copy_from_slice(&word.to_le_bytes());
        }
        out.copy_from_slice(&full[..self.out_len]);
    }

    /// Finalizes the hash and returns a `Vec<u8>` of length `out_len`.
    #[must_use]
    pub fn finalize_vec(self) -> Vec<u8> {
        let mut out = vec![0u8; self.out_len];
        self.finalize_into(&mut out);
        out
    }
}

#[inline]
fn mix(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64) {
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
    v[d] = (v[d] ^ v[a]).rotate_right(32);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(24);
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
    v[d] = (v[d] ^ v[a]).rotate_right(16);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(63);
}

fn compress(h: &mut [u64; 8], block: &[u8; 128], t: u128, last: bool) {
    let mut m = [0u64; 16];
    for (i, chunk) in block.as_chunks::<8>().0.iter().enumerate() {
        m[i] = u64::from_le_bytes(*chunk);
    }

    let mut v = [0u64; 16];
    v[..8].copy_from_slice(h);
    v[8..16].copy_from_slice(&IV);
    v[12] ^= t as u64;
    v[13] ^= (t >> 64) as u64;
    if last {
        v[14] = !v[14];
    }

    for r in 0..12 {
        let s = &SIGMA[r % 10];
        mix(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
        mix(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
        mix(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
        mix(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
        mix(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
        mix(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
        mix(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
        mix(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
    }

    for i in 0..8 {
        h[i] ^= v[i] ^ v[i + 8];
    }
}

/// Computes a variable-length (`1..=64` byte) BLAKE2b digest over `data`.
#[must_use]
pub fn blake2b_var(out_len: usize, data: &[&[u8]]) -> Vec<u8> {
    let mut h = Blake2b::new(out_len);
    for item in data {
        h.update(item);
    }
    h.finalize_vec()
}

/// Computes the 64-byte BLAKE2b-512 digest of the plain concatenation of `data`.
#[must_use]
pub fn blake2b_512(data: &[&[u8]]) -> [u8; 64] {
    let mut h = Blake2b::new(64);
    for item in data {
        h.update(item);
    }
    let mut out = [0u8; 64];
    h.finalize_into(&mut out);
    out
}

/// Computes the 32-byte BLAKE2b-256 digest of the plain concatenation of `data`.
#[must_use]
pub fn blake2b_256(data: &[&[u8]]) -> [u8; 32] {
    let mut h = Blake2b::new(32);
    for item in data {
        h.update(item);
    }
    let mut out = [0u8; 32];
    h.finalize_into(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex::encode_hex;

    #[test]
    fn rfc7693_blake2b_vectors_and_streaming_boundaries() {
        assert_eq!(
            encode_hex(&blake2b_512(&[])),
            "786a02f742015903c6c6fd852552d272912f4740e15847618a86e217f71f5419d25e1031afee585313896444934eb04b903a685b1448b755d56f701afe9be2ce"
        );
        assert_eq!(
            encode_hex(&blake2b_512(&[b"abc"])),
            "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
        );
        assert_eq!(
            encode_hex(&blake2b_256(&[])),
            "0e5751c026e543b2e8ab2eb06099daa1d1e5df47778f7787faab45cdf12fe3a8"
        );
        assert_eq!(
            encode_hex(&blake2b_256(&[b"abc"])),
            "bddd813c634239723171ef3fee98579b94964e3bb1cb3e427262c8c068d52319"
        );

        // Verify exact 128-byte and 256-byte block-boundary streaming equivalence.
        for len in [127usize, 128, 129, 256, 300] {
            let payload: Vec<u8> = (0..len).map(|i| (i * 37) as u8).collect();
            let one_shot = blake2b_512(&[&payload]);
            let mut h = Blake2b::new(64);
            for chunk in payload.chunks(13) {
                h.update(chunk);
            }
            let mut streamed = [0u8; 64];
            h.finalize_into(&mut streamed);
            assert_eq!(streamed, one_shot, "streaming mismatch at len={len}");
        }

        // Verify variable output lengths (used by Argon2id H').
        let v16 = blake2b_var(16, &[b"abc"]);
        assert_eq!(v16.len(), 16);
        let v32 = blake2b_var(32, &[b"abc"]);
        assert_eq!(v32.as_slice(), &blake2b_256(&[b"abc"]));
    }
}
