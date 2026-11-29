//! Argon2id password key stretching matching Go `wallet/password.go`.
//!
//! Parameters match `golang.org/x/crypto/argon2.IDKey(password, salt, 1, 64*1024, 4, 32)`:
//! - Algorithm: Argon2id v0x13
//! - Time cost (`t`): `1`
//! - Memory cost (`m`): `65536` KiB (`64 * 1024`)
//! - Parallelism (`p`): `4`
//! - Derived key length: `32` bytes
//! - Random salt length: `16` bytes
//!
//! Uses the `argon2` crate fast path for standard salts (`>= 8` bytes) and an exact RFC 9106 /
//! `golang.org/x/crypto/argon2` Argon2id v0x13 fallback for `< 8`-byte salts (since Go's
//! `argon2.IDKey` imposes no minimum salt length and `ReadKeyFile` does not reject short salts).

use argon2::{Algorithm, Argon2, Params, Version, MIN_SALT_LEN};
use zenon_common::crypto::{blake2b_256, blake2b_512};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::crypto::get_entropy_csprng;
use crate::errors::WalletError;
use crate::keyfile::Argon2Params;

/// Argon2id iteration count (`t = 1`).
pub const ARGON2_TIME: u32 = 1;
/// Argon2id memory size in KiB (`m = 64 * 1024 = 65536`).
pub const ARGON2_MEMORY_KIB: u32 = 64 * 1024;
/// Argon2id degree of parallelism (`p = 4`).
pub const ARGON2_THREADS: u32 = 4;
/// Argon2id derived key length in bytes (`32`).
pub const ARGON2_KEY_LEN: usize = 32;
/// Random salt length generated when encrypting a `KeyStore` (`16` bytes).
pub const ARGON2_SALT_LEN: usize = 16;

/// Derives a 32-byte key from `password` and `salt` using Zenon's exact Argon2id parameters
/// (`t=1, m=65536 KiB, p=4, out=32`), matching Go `golang.org/x/crypto/argon2.IDKey` for all
/// salt lengths (including `< 8`-byte salts).
pub fn derive_argon2id_key(
    password: &[u8],
    salt: &[u8],
) -> Result<[u8; ARGON2_KEY_LEN], WalletError> {
    if salt.len() < MIN_SALT_LEN {
        return derive_argon2id_rfc9106(password, salt);
    }

    let params = Params::new(
        ARGON2_MEMORY_KIB,
        ARGON2_TIME,
        ARGON2_THREADS,
        Some(ARGON2_KEY_LEN),
    )
    .map_err(|e| WalletError::Argon2(e.to_string()))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = [0u8; ARGON2_KEY_LEN];
    argon2
        .hash_password_into(password, salt, &mut out)
        .map_err(|e| WalletError::Argon2(e.to_string()))?;
    Ok(out)
}

/// Pure-Rust RFC 9106 Argon2id v0x13 implementation (`t=1, m=65536 KiB, p=4, out=32`) with no
/// minimum salt length, matching `golang.org/x/crypto/argon2.IDKey` byte-for-byte.
pub(crate) fn derive_argon2id_rfc9106(
    password: &[u8],
    salt: &[u8],
) -> Result<[u8; ARGON2_KEY_LEN], WalletError> {
    const SYNC_POINTS: usize = 4;
    const ADDRESSES_IN_BLOCK: usize = 128;
    const ARGON2_VERSION_13: u32 = 0x13;
    const ARGON2_TYPE_ID: u32 = 2;

    let pwd_len = u32::try_from(password.len())
        .map_err(|_| WalletError::Argon2("password length exceeds u32::MAX".to_string()))?;
    let salt_len = u32::try_from(salt.len())
        .map_err(|_| WalletError::Argon2("salt length exceeds u32::MAX".to_string()))?;

    let lanes = ARGON2_THREADS as usize;
    let iterations = ARGON2_TIME as usize;
    let segment_length = (ARGON2_MEMORY_KIB as usize) / (lanes * SYNC_POINTS);
    let lane_length = segment_length * SYNC_POINTS;
    let block_count = lane_length * lanes;

    // H_0 = Blake2b-512(p || T || m || t || v || y || len(P) || P || len(S) || S || len(K)=0 || len(X)=0)
    let p_le = ARGON2_THREADS.to_le_bytes();
    let out_le = (ARGON2_KEY_LEN as u32).to_le_bytes();
    let m_le = ARGON2_MEMORY_KIB.to_le_bytes();
    let t_le = ARGON2_TIME.to_le_bytes();
    let v_le = ARGON2_VERSION_13.to_le_bytes();
    let y_le = ARGON2_TYPE_ID.to_le_bytes();
    let pwd_len_le = pwd_len.to_le_bytes();
    let salt_len_le = salt_len.to_le_bytes();
    let zero_le = 0u32.to_le_bytes();

    let mut initial_hash = blake2b_512(&[
        &p_le,
        &out_le,
        &m_le,
        &t_le,
        &v_le,
        &y_le,
        &pwd_len_le,
        password,
        &salt_len_le,
        salt,
        &zero_le,
        &zero_le,
    ]);

    let mut memory = vec![Block::ZERO; block_count];

    // Initialize the first two blocks of every lane: B[lane][0..2] = H'(1024, H_0 || i || lane).
    let mut block_bytes = [0u8; BLOCK_BYTES];
    for (lane, lane_blocks) in memory.chunks_exact_mut(lane_length).enumerate() {
        let lane_le = (lane as u32).to_le_bytes();
        for (i, block) in lane_blocks[..2].iter_mut().enumerate() {
            let i_le = (i as u32).to_le_bytes();
            blake2b_long_1024(&[&initial_hash, &i_le, &lane_le], &mut block_bytes);
            block.load_le(&block_bytes);
        }
    }
    initial_hash.zeroize();
    block_bytes.zeroize();

    // Fill memory blocks across passes, slices, and lanes.
    let zero_block = Block::ZERO;
    let mut address_block = Block::ZERO;
    let mut input_block = Block::ZERO;

    for pass in 0..iterations {
        for slice in 0..SYNC_POINTS {
            let data_independent = pass == 0 && slice < SYNC_POINTS / 2;

            for lane in 0..lanes {
                if data_independent {
                    address_block = Block::ZERO;
                    input_block = Block::ZERO;
                    input_block.0[0] = pass as u64;
                    input_block.0[1] = lane as u64;
                    input_block.0[2] = slice as u64;
                    input_block.0[3] = block_count as u64;
                    input_block.0[4] = iterations as u64;
                    input_block.0[5] = u64::from(ARGON2_TYPE_ID);
                }

                let first_block = if pass == 0 && slice == 0 {
                    if data_independent {
                        update_address_block(&mut address_block, &mut input_block, &zero_block);
                    }
                    2
                } else {
                    0
                };

                let base_index = lane * lane_length + slice * segment_length;
                let mut prev_index = if slice == 0 && first_block == 0 {
                    base_index + lane_length - 1
                } else {
                    base_index + first_block - 1
                };

                for (cur_index, block) in
                    (base_index + first_block..).zip(first_block..segment_length)
                {
                    let rand = if data_independent {
                        let addr_idx = block % ADDRESSES_IN_BLOCK;
                        if addr_idx == 0 {
                            update_address_block(&mut address_block, &mut input_block, &zero_block);
                        }
                        address_block.0[addr_idx]
                    } else {
                        memory[prev_index].0[0]
                    };

                    let ref_lane = if pass == 0 && slice == 0 {
                        lane
                    } else {
                        ((rand >> 32) as usize) % lanes
                    };

                    let ref_area_size = if pass == 0 {
                        if slice == 0 {
                            block - 1
                        } else if ref_lane == lane {
                            slice * segment_length + block - 1
                        } else {
                            slice * segment_length - usize::from(block == 0)
                        }
                    } else if ref_lane == lane {
                        lane_length - segment_length + block - 1
                    } else {
                        lane_length - segment_length - usize::from(block == 0)
                    };

                    let mut map = rand & 0xffff_ffff;
                    map = (map * map) >> 32;
                    let rel_pos =
                        ref_area_size - 1 - (((ref_area_size as u64) * map) >> 32) as usize;

                    let start_pos = if pass != 0 && slice != SYNC_POINTS - 1 {
                        (slice + 1) * segment_length
                    } else {
                        0
                    };

                    let lane_idx = (start_pos + rel_pos) % lane_length;
                    let ref_index = ref_lane * lane_length + lane_idx;

                    let compressed = Block::compress(&memory[prev_index], &memory[ref_index]);
                    if pass == 0 {
                        memory[cur_index] = compressed;
                    } else {
                        memory[cur_index].xor_assign(&compressed);
                    }

                    prev_index = cur_index;
                }
            }
        }
    }

    address_block.zeroize();
    input_block.zeroize();

    // Finalize: XOR the last block of each lane, then compute H'(32, C) = Blake2b-256(le32(32) || C).
    let mut final_block = memory[lane_length - 1];
    for lane in 1..lanes {
        let last_idx = lane * lane_length + (lane_length - 1);
        final_block.xor_assign(&memory[last_idx]);
    }
    for block in &mut memory {
        block.zeroize();
    }

    let mut final_bytes = [0u8; BLOCK_BYTES];
    final_block.store_le(&mut final_bytes);
    final_block.zeroize();

    let out = blake2b_256(&[&(ARGON2_KEY_LEN as u32).to_le_bytes(), &final_bytes]);
    final_bytes.zeroize();
    Ok(out)
}

const BLOCK_WORDS: usize = 128;
const BLOCK_BYTES: usize = BLOCK_WORDS * 8;

/// RFC 9106 `H'` variable-length Blake2b hash specialized for 1024-byte Argon2 blocks.
fn blake2b_long_1024(inputs: &[&[u8]], out: &mut [u8; BLOCK_BYTES]) {
    const HALF: usize = 32;
    let len_le = (BLOCK_BYTES as u32).to_le_bytes();

    // Build initial input list `[&len_le, inputs...]` on stack (at most 4 slices).
    let mut prefixed = [&len_le[..]; 4];
    let count = 1 + inputs.len();
    debug_assert!(count <= prefixed.len());
    for (dst, src) in prefixed[1..count].iter_mut().zip(inputs.iter()) {
        *dst = src;
    }

    let mut last = blake2b_512(&prefixed[..count]);
    out[..HALF].copy_from_slice(&last[..HALF]);

    // 29 intermediate 32-byte halves -> out[32..960].
    let mut offset = HALF;
    while BLOCK_BYTES - offset > 64 {
        last = blake2b_512(&[&last]);
        out[offset..offset + HALF].copy_from_slice(&last[..HALF]);
        offset += HALF;
    }

    // Remaining 64 bytes -> out[960..1024] via full Blake2b-512.
    last = blake2b_512(&[&last]);
    out[offset..].copy_from_slice(&last);
    last.zeroize();
}

#[derive(Copy, Clone, Zeroize)]
struct Block([u64; BLOCK_WORDS]);

impl Block {
    const ZERO: Self = Self([0u64; BLOCK_WORDS]);

    #[inline]
    fn load_le(&mut self, bytes: &[u8; BLOCK_BYTES]) {
        let (chunks, _) = bytes.as_chunks::<8>();
        for (dst, chunk) in self.0.iter_mut().zip(chunks) {
            *dst = u64::from_le_bytes(*chunk);
        }
    }

    #[inline]
    fn store_le(&self, bytes: &mut [u8; BLOCK_BYTES]) {
        let (chunks, _) = bytes.as_chunks_mut::<8>();
        for (src, chunk) in self.0.iter().zip(chunks) {
            *chunk = src.to_le_bytes();
        }
    }

    #[inline]
    fn xor_assign(&mut self, rhs: &Self) {
        for (dst, src) in self.0.iter_mut().zip(rhs.0.iter()) {
            *dst ^= *src;
        }
    }

    #[inline]
    fn compress(rhs: &Self, lhs: &Self) -> Self {
        let mut r = *rhs;
        r.xor_assign(lhs);

        let mut q = r;
        // Row-wise Blake2b round permutation P.
        for row in q.0.as_chunks_mut::<16>().0 {
            blake2b_round(row);
        }

        // Column-wise Blake2b round permutation P.
        for i in 0..8 {
            let b = i * 2;
            let mut col = [
                q.0[b],
                q.0[b + 1],
                q.0[b + 16],
                q.0[b + 17],
                q.0[b + 32],
                q.0[b + 33],
                q.0[b + 48],
                q.0[b + 49],
                q.0[b + 64],
                q.0[b + 65],
                q.0[b + 80],
                q.0[b + 81],
                q.0[b + 96],
                q.0[b + 97],
                q.0[b + 112],
                q.0[b + 113],
            ];
            blake2b_round(&mut col);
            q.0[b] = col[0];
            q.0[b + 1] = col[1];
            q.0[b + 16] = col[2];
            q.0[b + 17] = col[3];
            q.0[b + 32] = col[4];
            q.0[b + 33] = col[5];
            q.0[b + 48] = col[6];
            q.0[b + 49] = col[7];
            q.0[b + 64] = col[8];
            q.0[b + 65] = col[9];
            q.0[b + 80] = col[10];
            q.0[b + 81] = col[11];
            q.0[b + 96] = col[12];
            q.0[b + 97] = col[13];
            q.0[b + 112] = col[14];
            q.0[b + 113] = col[15];
        }

        q.xor_assign(&r);
        q
    }
}

#[inline]
fn update_address_block(address_block: &mut Block, input_block: &mut Block, zero_block: &Block) {
    input_block.0[6] += 1;
    *address_block = Block::compress(zero_block, input_block);
    *address_block = Block::compress(zero_block, address_block);
}

#[inline]
fn gb(a: &mut u64, b: &mut u64, c: &mut u64, d: &mut u64) {
    const LO32: u64 = 0xffff_ffff;
    *a = a
        .wrapping_add(*b)
        .wrapping_add(2u64.wrapping_mul((*a & LO32).wrapping_mul(*b & LO32)));
    *d = (*d ^ *a).rotate_right(32);
    *c = c
        .wrapping_add(*d)
        .wrapping_add(2u64.wrapping_mul((*c & LO32).wrapping_mul(*d & LO32)));
    *b = (*b ^ *c).rotate_right(24);

    *a = a
        .wrapping_add(*b)
        .wrapping_add(2u64.wrapping_mul((*a & LO32).wrapping_mul(*b & LO32)));
    *d = (*d ^ *a).rotate_right(16);
    *c = c
        .wrapping_add(*d)
        .wrapping_add(2u64.wrapping_mul((*c & LO32).wrapping_mul(*d & LO32)));
    *b = (*b ^ *c).rotate_right(63);
}

#[inline]
fn blake2b_round(v: &mut [u64; 16]) {
    let [v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13, v14, v15] = v;
    gb(v0, v4, v8, v12);
    gb(v1, v5, v9, v13);
    gb(v2, v6, v10, v14);
    gb(v3, v7, v11, v15);
    gb(v0, v5, v10, v15);
    gb(v1, v6, v11, v12);
    gb(v2, v7, v8, v13);
    gb(v3, v4, v9, v14);
}

/// Stretched password key and salt, zeroized on drop.
///
/// Mirrors Go `passwordHash` in `wallet/password.go`.
#[derive(Zeroize, ZeroizeOnDrop)]
pub(crate) struct PasswordHash {
    pub(crate) password: [u8; ARGON2_KEY_LEN],
    pub(crate) salt: Vec<u8>,
}

impl PasswordHash {
    /// Generates a fresh 16-byte CSPRNG salt and stretches `password` with Argon2id.
    pub(crate) fn from_password(password: &str) -> Result<Self, WalletError> {
        let salt = get_entropy_csprng(ARGON2_SALT_LEN);
        let key = derive_argon2id_key(password.as_bytes(), &salt)?;
        Ok(Self {
            password: key,
            salt,
        })
    }

    /// Stretches `password` with the salt stored in `params` using Argon2id.
    pub(crate) fn from_json(password: &str, params: &Argon2Params) -> Result<Self, WalletError> {
        let salt = params.salt.clone();
        let key = derive_argon2id_key(password.as_bytes(), &salt)?;
        Ok(Self {
            password: key,
            salt,
        })
    }
}
